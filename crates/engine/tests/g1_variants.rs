//! Package variants (BACKLOG B11, slice 1): one build writes every target and its variants,
//! with excludes, `define`, world names, derived UUIDs, own release records and `forbid`.

mod b1_common;
mod c3_common;
use b1_common::{FakeHost, errors, has, write};
use beacon_engine::build::{BuildOptions, BuildOutcome, ReleaseOptions, Session};
use beacon_engine::diag::Code;
use beacon_engine::host::{BundleRequest, BundleResult, Bundler};
use beacon_engine::lock::variant_uuid;
use c3_common::{Zip, lock, read_zip};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

/// Writes the `define` it was given into the bundle, so tests see what reached esbuild.
struct DefineBundler;

impl Bundler for DefineBundler {
    fn bundle(&self, req: &BundleRequest) -> BundleResult {
        BundleResult {
            code: Some(format!(
                "// define {}\n",
                serde_json::to_string(req.define).unwrap()
            )),
            map: req.sourcemap.then(|| "{}".into()),
            inputs: req.entries.iter().cloned().collect(),
            external_inputs: false,
            diagnostics: vec![],
        }
    }
    fn version(&self) -> Option<String> {
        Some("fake 1".into())
    }
}

fn fixture() -> tempfile::TempDir {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let name = e.file_name();
            if ["dist", ".beacon"].contains(&name.to_str().unwrap()) {
                continue;
            }
            if e.file_type().unwrap().is_dir() {
                copy(&e.path(), &to.join(&name));
            } else {
                std::fs::copy(e.path(), to.join(&name)).unwrap();
            }
        }
    }
    let d = tempfile::tempdir().unwrap();
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/variants"),
        d.path(),
    );
    d
}

fn run(p: &Path, target: Option<&str>, release: bool) -> BuildOutcome {
    let opts = BuildOptions {
        target: target.map(String::from),
        all: target.is_none(),
        out: Some(p.join("out")),
        trusted: true,
        release: release.then(ReleaseOptions::default),
        ..Default::default()
    };
    Session::new(
        p,
        opts,
        Box::new(FakeHost(Arc::new(AtomicUsize::new(0)))),
        Some(Box::new(DefineBundler)),
    )
    .build()
}

fn ok(r: &BuildOutcome) {
    assert!(errors(r).is_empty(), "{:?}", r.diagnostics);
}

/// Artifact file names (no directory) of a build.
fn names(r: &BuildOutcome) -> BTreeSet<String> {
    r.report
        .artifacts
        .iter()
        .map(|a| {
            Path::new(a)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn zip(p: &Path, name: &str) -> Zip {
    read_zip(p.join("out").join(name).to_str().unwrap())
}

fn json(z: &Zip, path: &str) -> Value {
    serde_json::from_slice(
        z.get(path)
            .unwrap_or_else(|| panic!("{path} in {:?}", z.keys())),
    )
    .unwrap()
}

fn text(z: &Zip, path: &str) -> String {
    String::from_utf8(z[path].clone()).unwrap()
}

fn edit_config(p: &Path, f: impl FnOnce(&mut Value)) {
    let mut c: Value =
        serde_json::from_slice(&std::fs::read(p.join("config.json")).unwrap()).unwrap();
    f(&mut c);
    write(p, "config.json", &serde_json::to_string_pretty(&c).unwrap());
}

const MUSIC: [&str; 2] = ["music/play.mcfunction", "music/theme.ogg"];

#[test]
fn one_build_writes_every_target_and_variant() {
    let d = fixture();
    let p = d.path();
    let r = run(p, None, false);
    ok(&r);
    assert_eq!(
        names(&r),
        [
            "beacon-variants-addon.mcaddon",
            "beacon-variants-addon-lite.mcaddon",
            "beacon-variants-template.mctemplate",
            "beacon-variants-template-lite.mctemplate",
            "beacon-variants-world.mcworld",
            "beacon-variants-world-lite.mcworld",
        ]
        .map(String::from)
        .into(),
    );
    // `--target` builds that target and its variants too
    let r = run(p, Some("world"), false);
    ok(&r);
    assert_eq!(
        names(&r),
        [
            "beacon-variants-world.mcworld",
            "beacon-variants-world-lite.mcworld"
        ]
        .map(String::from)
        .into()
    );

    let (base, lite) = (
        zip(p, "beacon-variants-world.mcworld"),
        zip(p, "beacon-variants-world-lite.mcworld"),
    );
    for m in MUSIC {
        assert!(base.keys().any(|k| k.ends_with(m)), "base ships {m}");
        assert!(!lite.keys().any(|k| k.ends_with(m)), "lite drops {m}");
    }
    // the rest is the same file set
    let strip = |z: &Zip| -> BTreeSet<String> {
        z.keys()
            .filter(|k| !MUSIC.iter().any(|m| k.ends_with(m)))
            .cloned()
            .collect()
    };
    assert_eq!(strip(&base), strip(&lite));

    // world display name
    assert_eq!(text(&base, "levelname.txt"), "beacon-variants");
    assert_eq!(text(&lite, "levelname.txt"), "Beacon Variants (Lite)");
    let has_bytes = |z: &Zip, s: &str| z["level.dat"].windows(s.len()).any(|w| w == s.as_bytes());
    assert!(has_bytes(&lite, "Beacon Variants (Lite)"));
    assert!(!has_bytes(&base, "(Lite)"));

    // the variant's `define` is merged over the target's
    let main = |z: &Zip| text(z, "behavior_packs/beacon-variants BP/scripts/main.js");
    assert!(main(&base).contains(r#"{"MUSIC":true}"#), "{}", main(&base));
    assert!(
        main(&lite).contains(r#"{"MUSIC":false}"#),
        "{}",
        main(&lite)
    );

    // no variant records until something is released
    assert!(lock(p).get("variants").is_none());
}

#[test]
fn variant_identity_is_derived_and_consistent() {
    let d = fixture();
    let p = d.path();
    ok(&run(p, None, false));
    let l = lock(p);
    let ed = &l["outputs"]["main"]["editions"]["bedrock"];
    let world = &l["worlds"]["worlds/main"]["editions"]["bedrock"];
    let base_ids: Vec<&str> = [
        &ed["BP"]["header"],
        &ed["BP"]["module"],
        &ed["RP"]["header"],
        &ed["RP"]["module"],
        &l["outputs"]["main"]["scriptModule"],
        &world["header"],
        &world["module"],
    ]
    .iter()
    .map(|v| v.as_str().unwrap())
    .collect();

    for name in [
        "beacon-variants-addon-lite.mcaddon",
        "beacon-variants-world-lite.mcworld",
        "beacon-variants-template-lite.mctemplate",
    ] {
        let z = zip(p, name);
        for (path, bytes) in &z {
            let s = String::from_utf8_lossy(bytes);
            for id in &base_ids {
                assert!(!s.contains(id), "{name}: {path} carries base uuid {id}");
            }
        }
    }

    let z = zip(p, "beacon-variants-template-lite.mctemplate");
    let bp = json(&z, "behavior_packs/beacon-variants BP/manifest.json");
    let rp = json(&z, "resource_packs/beacon-variants RP/manifest.json");
    let derived = |v: &Value| variant_uuid("lite", v.as_str().unwrap());
    assert_eq!(bp["header"]["uuid"], derived(&ed["BP"]["header"]));
    assert_eq!(bp["modules"][0]["uuid"], derived(&ed["BP"]["module"]));
    assert_eq!(rp["header"]["uuid"], derived(&ed["RP"]["header"]));
    let script = bp["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["type"] == "script")
        .unwrap();
    assert_eq!(
        script["uuid"],
        derived(&l["outputs"]["main"]["scriptModule"])
    );
    // BP -> RP dependency and the world pack lists point at the embedded packs
    assert!(
        bp["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["uuid"] == rp["header"]["uuid"])
    );
    assert_eq!(
        json(&z, "world_behavior_packs.json")[0]["pack_id"],
        bp["header"]["uuid"]
    );
    assert_eq!(
        json(&z, "world_resource_packs.json")[0]["pack_id"],
        rp["header"]["uuid"]
    );
    let wt = json(&z, "manifest.json");
    assert_eq!(wt["header"]["uuid"], derived(&world["header"]));
    assert_eq!(wt["modules"][0]["uuid"], derived(&world["module"]));

    // the base keeps the lock's own UUIDs
    let z = zip(p, "beacon-variants-template.mctemplate");
    assert_eq!(json(&z, "manifest.json")["header"]["uuid"], world["header"]);

    // `uuidSeed` replaces the name as the seed
    edit_config(p, |c| {
        c["beacon"]["variants"]["lite"]["uuidSeed"] = "kept".into()
    });
    ok(&run(p, Some("template"), false));
    let z = zip(p, "beacon-variants-template-lite.mctemplate");
    assert_eq!(
        json(&z, "manifest.json")["header"]["uuid"],
        variant_uuid("kept", world["header"].as_str().unwrap())
    );
}

#[test]
fn variants_are_released_on_their_own() {
    let d = fixture();
    let p = d.path();
    let vers = |r: &BuildOutcome| -> BTreeSet<(String, Option<String>, [u32; 3])> {
        ok(r);
        r.report
            .packs
            .iter()
            .map(|v| (v.pack.clone(), v.variant.clone(), v.version))
            .collect()
    };
    let got = |s: &BTreeSet<(String, Option<String>, [u32; 3])>, k: &str, v: Option<&str>, ver| {
        s.contains(&(k.to_owned(), v.map(String::from), ver))
    };
    let first = vers(&run(p, None, true));
    for v in [None, Some("lite")] {
        for k in ["main/BP", "main/RP", "world:worlds/main"] {
            assert!(got(&first, k, v, [1, 0, 0]), "{k} {v:?} in {first:?}");
        }
    }
    assert!(lock(p)["variants"]["lite"]["releases"]["main/BP"]["bedrock"]["hash"].is_string());

    // a change the variant excludes bumps only the base
    write(
        p,
        "src/game/functions/music/play.mcfunction",
        "say louder\n",
    );
    let s = vers(&run(p, None, true));
    assert!(got(&s, "main/BP", None, [1, 0, 1]), "{s:?}");
    assert!(got(&s, "main/BP", Some("lite"), [1, 0, 0]), "{s:?}");
    assert!(
        got(&s, "world:worlds/main", Some("lite"), [1, 0, 0]),
        "{s:?}"
    );

    // a shared change bumps both
    write(p, "src/game/functions/start.mcfunction", "say v2\n");
    let s = vers(&run(p, None, true));
    assert!(got(&s, "main/BP", None, [1, 0, 2]), "{s:?}");
    assert!(got(&s, "main/BP", Some("lite"), [1, 0, 1]), "{s:?}");
    assert!(got(&s, "main/RP", Some("lite"), [1, 0, 0]), "{s:?}");

    // a plain build ships the released versions without "release behind" warnings
    let r = run(p, None, false);
    ok(&r);
    assert!(!has(&r, Code::PackReleaseBehind), "{:?}", r.diagnostics);
    let z = zip(p, "beacon-variants-world-lite.mcworld");
    assert_eq!(
        json(&z, "behavior_packs/beacon-variants BP/manifest.json")["header"]["version"],
        serde_json::json!([1, 0, 1])
    );
}

#[test]
fn forbid_blocks_the_build() {
    let d = fixture();
    let p = d.path();
    // the variant no longer excludes the sound but still forbids it
    edit_config(p, |c| {
        c["beacon"]["variants"]["lite"]["exclude"] =
            serde_json::json!(["BP/functions/game/music/**"])
    });
    let r = run(p, None, false);
    assert!(has(&r, Code::VariantForbidden), "{:?}", r.diagnostics);
    let d = r
        .diagnostics
        .iter()
        .find(|d| d.code == Code::VariantForbidden)
        .unwrap();
    assert!(
        d.message.contains("main/RP/sounds/game/music/theme.ogg"),
        "{}",
        d.message
    );
    assert!(r.report.artifacts.is_empty(), "{:?}", r.report.artifacts);
}

#[test]
fn bad_variant_config_is_reported() {
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 6] = [
        ("unknown variant", |c| {
            c["beacon"]["targets"]["world"]["variants"] = serde_json::json!(["nope"])
        }),
        (
            "not supported on dev",
            |c| {
                c["beacon"]["targets"]["d"] = serde_json::json!({"edition": "bedrock", "artifact": "dev", "variants": ["lite"]})
            },
        ),
        (
            "same artifact name",
            |c| c["beacon"]["targets"]["world-lite"] = serde_json::json!({"edition": "bedrock", "artifact": "mcworld", "world": "worlds/main"}),
        ),
        ("suffix must be", |c| {
            c["beacon"]["variants"]["lite"]["suffix"] = " lite/..".into()
        }),
        ("same uuidSeed", |c| {
            c["beacon"]["variants"]["other"] = serde_json::json!({"uuidSeed": "lite"})
        }),
        ("bad exclude glob", |c| {
            c["beacon"]["variants"]["lite"]["exclude"] = serde_json::json!(["RP/[x"])
        }),
    ];
    for (want, f) in cases {
        let d = fixture();
        let p = d.path();
        edit_config(p, f);
        let r = run(p, None, false);
        let e = errors(&r);
        assert!(
            e.iter()
                .any(|d| d.code == Code::ConfigField && d.message.contains(want)),
            "{want}: {:?}",
            r.diagnostics
        );
        assert!(
            r.report.artifacts.is_empty(),
            "{want}: {:?}",
            r.report.artifacts
        );
    }
}

#[test]
fn two_editions_keep_their_own_variant_releases() {
    let d = fixture();
    let p = d.path();
    edit_config(p, |c| {
        c["beacon"]["targets"]["edu"] = serde_json::json!({
            "edition": "education", "artifact": "mcworld", "world": "worlds/main",
            "targetVersion": "1.21.50", "variants": ["lite"]
        });
        // the `<output>/...` form names one output
        c["beacon"]["variants"]["lite"]["exclude"] = serde_json::json!([
            "main/RP/sounds/game/music/**",
            "main/BP/functions/game/music/**"
        ]);
    });
    let rec = |p: &Path, ed: &str| {
        lock(p)["variants"]["lite"]["releases"]["main/BP"][ed]["version"].clone()
    };
    ok(&run(p, None, true));
    assert_eq!(rec(p, "bedrock"), serde_json::json!([1, 0, 0]));
    assert_eq!(rec(p, "education"), serde_json::json!([1, 0, 0]));
    write(p, "src/game/functions/start.mcfunction", "say v2\n");
    ok(&run(p, None, true));
    assert_eq!(rec(p, "bedrock"), serde_json::json!([1, 0, 1]));
    assert_eq!(rec(p, "education"), serde_json::json!([1, 0, 1]));
    let z = zip(p, "beacon-variants-edu-lite.mcworld");
    assert!(!z.keys().any(|k| k.contains("music")), "{:?}", z.keys());
}

#[test]
fn a_project_without_variants_has_no_variant_records() {
    let d = fixture();
    let p = d.path();
    edit_config(p, |c| {
        c["beacon"].as_object_mut().unwrap().remove("variants");
        for t in c["beacon"]["targets"].as_object_mut().unwrap().values_mut() {
            t.as_object_mut().unwrap().remove("variants");
        }
    });
    let r = run(p, None, true);
    ok(&r);
    assert_eq!(r.report.artifacts.len(), 3);
    assert!(r.report.packs.iter().all(|v| v.variant.is_none()));
    let l = lock(p);
    assert!(l.get("variants").is_none(), "{l}");
    assert!(l["outputs"]["main"]["editions"]["bedrock"]["BP"]["release"].is_object());
}
