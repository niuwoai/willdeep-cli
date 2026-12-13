use std::process::Command;

#[test]
fn code_map_works_without_home_config_provider_or_daemon() {
    let tmp = std::env::temp_dir().join(format!("willdeep-map-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&tmp).unwrap();
    let home = tmp.join("unconfigured");
    std::fs::write(
        tmp.join("lib.rs"),
        "fn make_panel() {\n    println!(\"broken fixture\");\n}\n",
    )
    .unwrap();
    for (args, json) in [
        (&["map", "broken", "fixture", "--json"][..], true),
        (&["--json", "map", "lib.rs:2:3"][..], true),
        (&["map", "--language", "en", "broken fixture"][..], false),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_willdeep"))
            .args(args)
            .arg("--workspace")
            .arg(&tmp)
            .env("WILLDEEP_HOME", &home)
            .env("WILLDEEP_CONFIG", home.join("missing.toml"))
            .env_remove("WILLDEEP_API_KEY")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        if json {
            let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(value["hits"][0]["enclosing"], "make_panel");
            assert_eq!(value["hits"][0]["path"], "lib.rs");
            assert_eq!(value["hits"][0]["line"], 2);
        } else {
            let result = String::from_utf8(output.stdout).unwrap();
            assert!(result.contains("Definition  lib.rs:1"), "{result}");
        }
    }
    assert!(!home.exists());
    std::fs::remove_dir_all(tmp).unwrap();
}
