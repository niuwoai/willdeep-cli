use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let home = std::env::temp_dir().join(format!("wd-gallery-{}", Uuid::new_v4()));
        fs::create_dir_all(home.join("plugin-media/studio")).unwrap();
        Self(home.canonicalize().unwrap())
    }

    fn host(&self, session: Uuid) -> PluginAiHost<'_> {
        PluginAiHost {
            home: &self.0,
            config_path: &self.0,
            usage_context: Some((session, self.0.clone())),
            origin_session: Some(session),
            production_session: None,
            production_prompt: false,
            workspaces: vec![self.0.clone()],
        }
    }

    fn file(&self, id: Uuid) -> PathBuf {
        self.0.join(format!("plugin-media/studio/image-{id}.png"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn image_bytes() -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(720, 360)
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[test]
fn gallery_binds_generated_files_to_the_host_session_and_original_bytes() {
    let f = Fixture::new();
    let session = Uuid::new_v4();
    let other = Uuid::new_v4();
    let id = Uuid::new_v4();
    let bytes = image_bytes();
    fs::write(f.file(id), &bytes).unwrap();
    record_image(&f.host(session), "studio", id, &bytes);
    let list = images(&f.0, session, &f.0).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], json!(id));
    assert_eq!(list[0]["width"], 720);
    assert!(!json!(list).to_string().contains(f.0.to_str().unwrap()));
    assert!(load_image(&f.0, other, &f.0, id, false).is_none());
    assert!(load_image(&f.0, session, Path::new("/other"), id, false).is_none());
    assert_eq!(load_image(&f.0, session, &f.0, id, false).unwrap().0, bytes);
    let thumbnail = load_image(&f.0, session, &f.0, id, true).unwrap().0;
    assert_eq!(image::load_from_memory(&thumbnail).unwrap().width(), 360);
    let mut changed = bytes;
    changed[15] ^= 1;
    fs::write(f.file(id), changed).unwrap();
    assert!(load_image(&f.0, session, &f.0, id, false).is_none());
}

#[test]
fn only_explicit_session_or_production_ownership_creates_an_entry() {
    let f = Fixture::new();
    let owner = Uuid::new_v4();
    let workflow = Uuid::new_v4();
    let mut host = f.host(workflow);
    let bytes = image_bytes();
    host.origin_session = None;
    record_image(&host, "studio", Uuid::new_v4(), &bytes);
    host.production_prompt = true;
    record_image(&host, "studio", Uuid::new_v4(), &bytes);
    host.production_session = Some(owner);
    record_image(&host, "../studio", Uuid::new_v4(), &bytes);
    record_image(&host, "studio", Uuid::new_v4(), b"<svg/>");
    record_image(&host, "studio", Uuid::new_v4(), &bytes);
    assert!(images(&f.0, workflow, &f.0).unwrap().is_empty());
    assert_eq!(images(&f.0, owner, &f.0).unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn symlinked_image_is_not_served_even_if_bytes_match() {
    let f = Fixture::new();
    let session = Uuid::new_v4();
    let id = Uuid::new_v4();
    let bytes = image_bytes();
    record_image(&f.host(session), "studio", id, &bytes);
    let target = f.0.join("private");
    fs::write(&target, &bytes).unwrap();
    std::os::unix::fs::symlink(target, f.file(id)).unwrap();
    assert!(load_image(&f.0, session, &f.0, id, false).is_none());
}

#[test]
fn production_entries_only_expose_host_selectors() {
    let mut items = vec![];
    let id = Uuid::new_v4();
    add_delivery(
        &mut items,
        id,
        5,
        &json!({
            "manifestBytes":3, "records":{"bytes":9},
            "episodes":[{"episodeOrder":1,"bytes":42,"filename":"/private", "url":"https://invalid.invalid"},
                {"episodeOrder":0,"bytes":4},{"episodeOrder":81,"bytes":4}]
        }),
    );
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["id"], format!("{id}/episode-1"));
    assert_eq!(items[0]["created"], 5000);
    assert_eq!(items[1]["kind"], "manifest");
    assert_eq!(items[2]["kind"], "records");
    assert!(!json!(items).to_string().contains("private"));
    assert!(!json!(items).to_string().contains("https"));
}

#[cfg(unix)]
#[test]
fn registration_never_writes_through_a_redirected_index() {
    let f = Fixture::new();
    let session = Uuid::new_v4();
    let other = f.0.join("other");
    fs::create_dir_all(&other).unwrap();
    fs::create_dir_all(f.0.join("runtime")).unwrap();
    std::os::unix::fs::symlink(&other, f.0.join("runtime/session-artifacts")).unwrap();
    record_image(&f.host(session), "studio", Uuid::new_v4(), &image_bytes());
    assert!(fs::read_dir(&other).unwrap().next().is_none());
}
