//! Phase 3 A3: Regolith profiles -> Beacon targets (fixture configs, plus two real
//! projects when they are on disk; never copied into the repo).
//!
//! The local tests skip unless their variable names a Regolith project directory:
//! `BEACON_LOCAL_REGOLITH_SYSTEM` (system_template, both editions) and
//! `BEACON_LOCAL_REGOLITH_MODULAR` (ModularMC). Each then also needs `<VAR>_WORLD` (the folder
//! under `worlds/`) and `<VAR>_WORLD_NAME` (the expected world name).

use beacon_engine::diag::Code;
use beacon_engine::migrate::RegolithConfig;
use beacon_engine::migrate::regolith::map_profiles;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn load(p: &Path) -> Option<RegolithConfig> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

fn fixture(name: &str) -> RegolithConfig {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../fixtures/migrate/regolith_config/{name}.json"
    ));
    load(&p).unwrap()
}

/// The project named by `var`, with its expected world folder and world name.
fn local(var: &str) -> Option<(PathBuf, RegolithConfig, String, String)> {
    let root = PathBuf::from(std::env::var_os(var)?);
    let cfg = load(&root.join("config.json"))?;
    let expected = |suffix: &str| {
        let key = format!("{var}{suffix}");
        std::env::var(&key).unwrap_or_else(|_| panic!("{var} is set, so {key} must be too"))
    };
    Some((root, cfg, expected("_WORLD"), expected("_WORLD_NAME")))
}

fn keys(v: &Value) -> Vec<&str> {
    v.as_object().unwrap().keys().map(String::as_str).collect()
}

#[test]
fn default_profile_is_dev() {
    let (t, d) = map_profiles(&fixture("default"), None);
    assert_eq!(t, json!({"dev": {"edition": "bedrock", "artifact": "dev"}}));
    assert!(d.is_empty());
}

#[test]
fn packaging_fixture_uses_pack_anything_output() {
    let (t, d) = map_profiles(&fixture("packaging"), None);
    assert_eq!(keys(&t), ["dev", "package"]);
    assert_eq!(
        t["package"],
        json!({"edition": "bedrock", "artifact": "mcaddon", "outputs": ["*"]})
    );
    // strip_debug has no equivalent
    assert!(
        d.iter()
            .any(|d| d.code == Code::MigrateToPort && d.message.contains("strip_debug"))
    );
    assert!(!d.iter().any(|d| d.message.contains("modular_mc")));
}

#[test]
fn edu_world_fixture() {
    let (t, d) = map_profiles(&fixture("edu_world"), None);
    assert_eq!(keys(&t), ["dev", "edu"]);
    assert_eq!(
        t["edu"],
        json!({"edition": "education", "artifact": "mcworld", "worldName": "Sample Lesson"})
    );
    assert!(
        d.iter()
            .any(|d| d.code == Code::MigrateToPort && d.message.contains("targets.edu"))
    );
}

#[test]
fn local_system_template_project() {
    let Some((root, cfg, world, world_name)) = local("BEACON_LOCAL_REGOLITH_SYSTEM") else {
        return;
    };
    let (t, d) = map_profiles(&cfg, Some(&root));
    assert_eq!(
        keys(&t),
        ["dev", "edu", "edu-dev", "edu-template", "template", "world"]
    );
    assert_eq!(t["dev"], json!({"edition": "bedrock", "artifact": "dev"}));
    assert_eq!(
        t["edu-dev"],
        json!({"edition": "education", "artifact": "dev"})
    );
    let w = &t["world"];
    assert_eq!(w["artifact"], "mcworld");
    assert_eq!(w["world"], format!("worlds/{world}"));
    assert_eq!(w["worldName"], world_name);
    assert_eq!(w["targetVersion"], "1.20.30");
    assert_eq!(w["levelDat"]["commandsEnabled"], false);
    assert_eq!(w["levelDat"]["XBLBroadcastIntent"], 1);
    assert_eq!(w["levelDat"]["Difficulty"], 2);
    assert_eq!(w["levelDat"]["GameType"], 2);
    assert_eq!(t["template"]["artifact"], "mctemplate");
    let e = &t["edu"];
    assert_eq!(
        (e["edition"].as_str(), e["world"].as_str()),
        (
            Some("education"),
            Some(format!("worlds/{world}_EDU").as_str())
        )
    );
    assert!(e.get("targetVersion").is_none());
    assert_eq!(t["edu-template"]["artifact"], "mctemplate");
    for f in ["debug_say_function_name", "print_lang_diff"] {
        assert!(
            d.iter()
                .any(|d| d.code == Code::MigrateDropped && d.message.contains(f)),
            "{f}"
        );
    }
    assert!(d.iter().any(|d| d.code == Code::MigrateToPort
        && d.message.contains("shapescape_custom_blocks_generator")));
}

#[test]
fn local_modular_project() {
    let Some((root, cfg, world, world_name)) = local("BEACON_LOCAL_REGOLITH_MODULAR") else {
        return;
    };
    let (t, d) = map_profiles(&cfg, Some(&root));
    assert_eq!(keys(&t), ["dev", "template", "world"]);
    assert_eq!(t["world"]["world"], format!("worlds/{world}"));
    assert_eq!(t["world"]["worldName"], world_name);
    assert!(t["world"].get("levelDat").is_none());
    assert!(
        d.iter()
            .any(|d| d.code == Code::MigrateToPort && d.message.contains("minify_json"))
    );
}
