use super::*;
use std::io::Write;
use willdeep_core::plugin::test_support::scratch_home;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const IDENTITY: &str = r#"{"name":"demo","version":"1.0.0"}"#;

fn bundle(write: impl FnOnce(&mut ZipWriter<Cursor<Vec<u8>>>)) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    write(&mut zip);
    zip.finish().unwrap().into_inner()
}

fn stored(files: &[(&str, &str)]) -> Vec<u8> {
    bundle(|zip| {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, content) in files {
            zip.start_file(name, options).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
    })
}

fn rejected(bytes: &[u8], code: &str) {
    let home = scratch_home("zip-rejected");
    let dest = home.join("incoming");
    fs::create_dir(&dest).unwrap();
    assert_eq!(extract(bytes, &dest).unwrap_err().to_string(), code);
    assert!(!home.join("outside").exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn stored_root_skips_macos_artifacts_caches_and_dependencies() {
    let stage = scratch_home("zip-root");
    let bytes = stored(&[
        (MANIFEST, IDENTITY),
        ("ui/index.html", "Hello"),
        ("ui/._index.html", "resource fork"),
        ("ui/.cache/item", "cache"),
        (".DS_Store", "metadata"),
        (".git/config", "git"),
        ("__MACOSX/.codex-plugin/plugin.json", "metadata"),
        ("node_modules/test/.codex-plugin/plugin.json", "nested dep"),
    ]);
    let root = extract(&bytes, &stage).unwrap();
    assert_eq!(root, stage);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
    assert_eq!(fs::read_dir(root.join("ui")).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(root.join("ui/index.html")).unwrap(),
        "Hello"
    );
    fs::remove_dir_all(stage).unwrap();
}

#[test]
fn deflated_github_wrapper_finds_one_nested_plugin_and_preserves_execution() {
    let stage = scratch_home("zip-github");
    let bytes = bundle(|zip| {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.add_directory("project-main/", options).unwrap();
        zip.start_file("project-main/README.md", options).unwrap();
        zip.write_all(b"project").unwrap();
        zip.start_file(format!("project-main/extension/{MANIFEST}"), options)
            .unwrap();
        zip.write_all(IDENTITY.as_bytes()).unwrap();
        zip.start_file(
            "project-main/extension/server/run",
            options.unix_permissions(0o755),
        )
        .unwrap();
        zip.write_all(b"example").unwrap();
    });
    let root = extract(&bytes, &stage).unwrap();
    assert_eq!(root, stage.join("project-main/extension"));
    assert!(!stage.join("project-main/README.md").exists());
    assert_eq!(fs::read_to_string(root.join(MANIFEST)).unwrap(), IDENTITY);
    let program = root.join("server/run");
    assert_eq!(fs::read_to_string(&program).unwrap(), "example");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            program.metadata().unwrap().permissions().mode() & 0o7777,
            0o700
        );
    }
    fs::remove_dir_all(stage).unwrap();
}

#[test]
fn rejects_missing_and_ambiguous_plugin_roots() {
    rejected(&stored(&[("README", "text")]), MISSING);
    rejected(
        &stored(&[
            (MANIFEST, IDENTITY),
            ("other/.codex-plugin/plugin.json", IDENTITY),
        ]),
        MULTIPLE,
    );
}

#[test]
fn rejects_path_escapes_aliases_symlinks_and_directory_conflicts() {
    for bad in [
        "../outside",
        "a/../outside",
        "/outside",
        "C:/outside",
        "a\\outside",
        "a:stream",
        "./.codex-plugin/plugin.json",
        ".codex-plugin/PLUGIN.JSON",
    ] {
        rejected(&stored(&[(MANIFEST, IDENTITY), (bad, "bad")]), INVALID);
    }
    rejected(
        &stored(&[
            (MANIFEST, IDENTITY),
            ("folder", "file"),
            ("folder/child", "data"),
        ]),
        INVALID,
    );
    let symlink = bundle(|zip| {
        zip.start_file(MANIFEST, SimpleFileOptions::default())
            .unwrap();
        zip.write_all(IDENTITY.as_bytes()).unwrap();
        zip.add_symlink("alias", "../outside", SimpleFileOptions::default())
            .unwrap();
    });
    rejected(&symlink, INVALID);
}

#[test]
fn rejects_malformed_data_and_nonempty_staging() {
    rejected(b"not a zip", INVALID);
    let mut bytes = stored(&[(MANIFEST, IDENTITY)]);
    let stage = scratch_home("zip-nonempty");
    fs::write(stage.join("existing"), b"keep").unwrap();
    assert!(extract(&bytes, &stage).is_err());
    assert_eq!(fs::read(stage.join("existing")).unwrap(), b"keep");
    fs::remove_dir_all(stage).unwrap();
    let pos = bytes
        .windows(IDENTITY.len())
        .position(|chunk| chunk == IDENTITY.as_bytes())
        .unwrap();
    bytes[pos] ^= 1;
    rejected(&bytes, INVALID);
}

#[test]
fn rejects_too_many_entries() {
    let bytes = bundle(|zip| {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for i in 0..=MAX_ENTRIES {
            zip.start_file(i.to_string(), options).unwrap();
        }
    });
    rejected(&bytes, TOO_LARGE);
}

#[test]
fn bounds_advertised_and_actual_sizes_without_large_fixtures() {
    let mut bytes = bundle(|zip| {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..=MAX_PACKAGE_BYTES / MAX_FILE_BYTES {
            let name = if i == 0 {
                MANIFEST.to_owned()
            } else {
                i.to_string()
            };
            zip.start_file(name, options).unwrap();
            zip.write_all(IDENTITY.as_bytes()).unwrap();
        }
    });
    // Patch only the two ZIP32 uncompressed-size fields for each member.
    let archive = ZipArchive::new(Cursor::new(bytes.clone())).unwrap();
    let set_size = |bytes: &mut [u8], i: usize, size: u32| {
        let entry = archive.by_index_data(i).unwrap();
        for offset in [entry.header_start() + 22, entry.central_header_start() + 24] {
            bytes[offset as usize..offset as usize + 4].copy_from_slice(&size.to_le_bytes());
        }
    };
    set_size(&mut bytes, 0, 2);
    rejected(&bytes, INVALID);
    set_size(&mut bytes, 0, MAX_FILE_BYTES as u32 + 1);
    rejected(&bytes, TOO_LARGE);
    for i in 0..archive.len() {
        set_size(&mut bytes, i, MAX_FILE_BYTES as u32);
    }
    rejected(&bytes, TOO_LARGE);
}
