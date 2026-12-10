//! Source map behaviour against real and hand-written maps. Fixtures under
//! tests/fixtures/sourcemap/esbuild come from a real esbuild bundle of two small TS files.

mod sourcemap {
    use std::fs;
    use std::path::{Path, PathBuf};

    use beacon_debugger::sourcemap::{Position, SourceMaps};

    fn pos(line: u32, column: u32) -> Position {
        Position { line, column }
    }

    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sourcemap/esbuild")
    }

    fn esbuild_maps() -> SourceMaps {
        let dir = fixture_dir();
        SourceMaps::new(dir.clone(), Some(dir.join("out")), None, false)
    }

    /// Fresh scratch directory under the cargo target dir.
    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sourcemap-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn base64(data: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |a, (i, b)| a | (*b as u32) << (16 - 8 * i));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[test]
    fn esbuild_relative_sources_forward() {
        let mut maps = esbuild_maps();
        let dir = fixture_dir();
        let main = dir.join("src/main.ts");
        assert_eq!(maps.generated_remote_path(&main).unwrap(), "main.js");
        assert_eq!(
            maps.generated_remote_path(&dir.join("src/math.ts"))
                .unwrap(),
            "main.js"
        );
        // `const total = add(1, 2);` -> generated line 11, column 0
        assert_eq!(
            maps.generated_position(&main, pos(3, 0)).unwrap(),
            Some(pos(11, 0))
        );
        assert_eq!(
            maps.generated_position(&dir.join("src/math.ts"), pos(2, 2))
                .unwrap(),
            Some(pos(3, 0))
        );
    }

    #[test]
    fn esbuild_reverse_and_unmapped_line() {
        let mut maps = esbuild_maps();
        let dir = fixture_dir();
        let got = maps.original_position("main.js", pos(11, 0)).unwrap();
        assert_eq!(got.source, dir.join("src/main.ts"));
        assert_eq!((got.line, got.column), (3, 0));
        let got = maps.original_position("main.js", pos(7, 2)).unwrap();
        assert_eq!(got.source, dir.join("src/math.ts"));
        assert_eq!(got.line, 7);
        // generated line 9 is the blank line between the two modules
        let err = maps.original_position("main.js", pos(9, 0)).unwrap_err();
        assert_eq!(
            err.0,
            "Could not map original position for main.js at line 9."
        );
        // a file no map covers
        let err = maps.original_position("nope.js", pos(1, 0)).unwrap_err();
        assert_eq!(
            err.0,
            "Could not map original position for nope.js at line 1."
        );
    }

    #[test]
    fn blank_line_slides_forward_then_bias_switches_to_glb() {
        let mut maps = esbuild_maps();
        let dir = fixture_dir();
        let main = dir.join("src/main.ts");
        let math = dir.join("src/math.ts");
        // blank line 4 of main.ts: LUB slides to the next mapped line (5 -> generated 12)
        assert_eq!(
            maps.generated_position(&main, pos(4, 0)).unwrap(),
            Some(pos(12, 0))
        );
        // blank line 5 of math.ts slides to line 6 (generated 6)
        assert_eq!(
            maps.generated_position(&math, pos(5, 0)).unwrap(),
            Some(pos(6, 0))
        );
        // past the end of math.ts the next mapping belongs to main.ts, so LUB is rejected;
        // only GLB resolves it (last math.ts mapping), and the bias then stays on GLB
        assert_eq!(
            maps.generated_position(&math, pos(100, 0)).unwrap(),
            Some(pos(8, 0))
        );
        let after = maps.generated_position(&main, pos(4, 0)).unwrap().unwrap();
        assert_eq!(after.line, 11, "GLB now slides backwards to main.ts line 3");
        // and past the end of the last source still resolves
        assert!(
            maps.generated_position(&main, pos(100, 0))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn bias_is_shared_with_reverse_lookups() {
        let mut maps = esbuild_maps();
        let dir = fixture_dir();
        // line 9 is unmapped under both biases and must not flip anything
        assert!(maps.original_position("main.js", pos(9, 0)).is_err());
        maps.generated_position(&dir.join("src/math.ts"), pos(100, 0))
            .unwrap();
        // GLB now: a column past the last mapping of generated line 3 still resolves on that line
        let got = maps.original_position("main.js", pos(3, 200)).unwrap();
        assert_eq!(got.line, 2);
    }

    /// Maps with tied keys; the expected values are what the npm source-map 0.7.4 consumer
    /// returns for the same inputs (compared with a differential run over ~50k lookups).
    fn tied_maps(name: &str, mappings: &str) -> (PathBuf, SourceMaps) {
        let dir = scratch(name);
        write(
            &dir.join("out/main.js.map"),
            &format!(
                r#"{{"version":3,"file":"main.js","sources":["../src/math.ts","../src/main.ts"],"names":[],"mappings":"{mappings}"}}"#
            ),
        );
        let maps = SourceMaps::new(dir.clone(), Some(dir.join("out")), None, false);
        (dir, maps)
    }

    #[test]
    fn tied_generated_positions_follow_the_reference_consumer() {
        // generated 4:6 maps to math.ts 1:6 and also to main.ts 2:9
        let mappings = "ACGS,IAGT;A,QDDE;QCDO;MDJH,ACCG";
        let (dir, mut maps) = tied_maps("tie-gen-exact", mappings);
        let got = maps.original_position("main.js", pos(4, 6)).unwrap();
        assert_eq!(got.source, dir.join("src/main.ts"));
        assert_eq!((got.line, got.column), (2, 9));
        // GLB path (nothing at or after column 11 on line 4): same tied run
        let (dir, mut maps) = tied_maps("tie-gen-glb", mappings);
        let got = maps.original_position("main.js", pos(4, 11)).unwrap();
        assert_eq!(got.source, dir.join("src/main.ts"));
        assert_eq!((got.line, got.column), (2, 9));
        // LUB path
        let (dir, mut maps) = tied_maps("tie-gen-lub", mappings);
        let got = maps.original_position("main.js", pos(4, 5)).unwrap();
        assert_eq!(got.source, dir.join("src/math.ts"));
        assert_eq!((got.line, got.column), (1, 6));
    }

    #[test]
    fn tied_original_positions_follow_the_reference_consumer() {
        // math.ts 7:0 is mapped from generated 2:9, 3:8 and 10:2
        let mappings = "A,E;CCQM,Q,ADFF,AAAJ;GCHM,A,KDGN,ACJG;W,A,ADID;;E,QCFA;GADK,IAEE;A,CDHA,KCAF,EACE;KDGF,ICJL;EDKA,AADF,QCDM";
        let (dir, mut maps) = tied_maps("tie-orig", mappings);
        let math = dir.join("src/math.ts");
        assert_eq!(
            maps.generated_position(&math, pos(7, 0)).unwrap(),
            Some(pos(10, 2))
        );
        // past the last math.ts mapping only GLB resolves; the bias stays switched
        assert_eq!(
            maps.generated_position(&math, pos(100, 0)).unwrap(),
            Some(pos(10, 2))
        );
        assert_eq!(
            maps.generated_position(&math, pos(7, 1)).unwrap(),
            Some(pos(10, 2))
        );
    }

    #[test]
    fn sourceless_segment_wins_a_tied_generated_position() {
        // generated 7:1 has both main.ts 8:2 and a source-less segment; the reference consumer
        // lands on the source-less one, so the lookup fails
        let mappings = "UCCC,ADCI;;CCDC,ADAE,Q;QAMJ,ACCE;ADRA,ICCG;E;C,AAMP,CAPC;A,A,ADAD,AAGI";
        let (_, mut maps) = tied_maps("tie-sourceless", mappings);
        assert!(maps.original_position("main.js", pos(7, 1)).is_err());
        let (_, mut maps) = tied_maps("tie-sourceless-2", mappings);
        assert!(maps.original_position("main.js", pos(8, 9)).is_err());
    }

    #[test]
    fn unknown_original_passes_through() {
        let mut maps = esbuild_maps();
        let other = Path::new("/somewhere/else.ts");
        assert_eq!(
            maps.generated_position(other, pos(5, 3)).unwrap(),
            Some(pos(5, 3))
        );
    }

    #[test]
    fn generated_remote_path_without_map() {
        let dir = scratch("nomap");
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("maps")), None, false);
        write(
            &dir.join("maps/a.js.map"),
            r#"{"version":3,"sources":["../src/a.ts"],"mappings":"AAAA"}"#,
        );
        // not covered by any map: path relative to the local root, '/'-separated
        assert_eq!(
            maps.generated_remote_path(&dir.join("scripts/deep/b.js"))
                .unwrap(),
            "scripts/deep/b.js"
        );
        // an unmapped .ts is an error, as upstream
        let err = maps
            .generated_remote_path(&dir.join("scripts/deep/b.ts"))
            .unwrap_err();
        assert!(err.0.starts_with("Could not find source map for "), "{err}");
        // no source_map_root at all
        let mut plain = SourceMaps::new(dir.clone(), None, None, false);
        assert_eq!(
            plain
                .generated_remote_path(&dir.join("scripts/b.js"))
                .unwrap(),
            "scripts/b.js"
        );
        assert_eq!(
            plain
                .generated_position(&dir.join("x.ts"), pos(2, 4))
                .unwrap(),
            Some(pos(2, 4))
        );
        let got = plain.original_position("scripts/b.js", pos(3, 1)).unwrap();
        assert_eq!(got.source, dir.join("scripts/b.js"));
        assert_eq!((got.line, got.column), (3, 1));
    }

    #[test]
    fn absolute_sources() {
        let dir = scratch("abs");
        let src = dir.join("elsewhere/x.ts");
        let map = format!(
            r#"{{"version":3,"file":"a.js","sources":[{}],"mappings":"AAAA;AACA"}}"#,
            serde_json::to_string(&src.to_string_lossy()).unwrap()
        );
        write(&dir.join("out/a.js.map"), &map);
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("out")), None, false);
        assert_eq!(maps.generated_remote_path(&src).unwrap(), "a.js");
        assert_eq!(
            maps.generated_position(&src, pos(2, 0)).unwrap(),
            Some(pos(2, 0))
        );
        let got = maps.original_position("a.js", pos(2, 0)).unwrap();
        assert_eq!(got.source, src);
        assert_eq!(got.line, 2);
    }

    #[test]
    fn source_root_is_prefixed() {
        let dir = scratch("srcroot");
        write(
            &dir.join("out/a.js.map"),
            r#"{"version":3,"file":"a.js","sourceRoot":"../src","sources":["x.ts"],"mappings":"AAAA;AACA"}"#,
        );
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("out")), None, false);
        let src = dir.join("src/x.ts");
        assert_eq!(maps.generated_remote_path(&src).unwrap(), "a.js");
        assert_eq!(
            maps.generated_position(&src, pos(2, 0)).unwrap(),
            Some(pos(2, 0))
        );
        assert_eq!(
            maps.original_position("a.js", pos(1, 0)).unwrap().source,
            src
        );
    }

    #[test]
    fn inline_js_maps() {
        let dir = scratch("inline");
        let map =
            r#"{"version":3,"sources":["../src/x.ts"],"mappings":"AAAA;AACA","file":"ignored.js"}"#;
        let js = format!(
            "var a = 1;\nvar b = 2;\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,{}\n",
            base64(map.as_bytes())
        );
        write(&dir.join("out/sub/a.js"), &js);
        // a .map next to it must be ignored in inline mode
        write(&dir.join("out/sub/zzz.js.map"), "not json");
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("out")), None, true);
        let src = dir.join("out/src/x.ts");
        // `file` is the js file name for inline maps
        assert_eq!(maps.generated_remote_path(&src).unwrap(), "sub/a.js");
        assert_eq!(
            maps.generated_position(&src, pos(2, 0)).unwrap(),
            Some(pos(2, 0))
        );
        assert_eq!(
            maps.original_position("sub/a.js", pos(1, 0))
                .unwrap()
                .source,
            src
        );
    }

    #[test]
    fn inline_without_map_names_the_file() {
        let dir = scratch("inline-missing");
        write(&dir.join("out/plain.js"), "var a = 1;\n");
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("out")), None, true);
        let err = maps.generated_remote_path(&dir.join("x.ts")).unwrap_err();
        assert_eq!(
            err.0,
            "Failed to load inline source maps for file: plain.js"
        );
    }

    #[test]
    fn missing_file_field_uses_map_name() {
        let dir = scratch("nofile");
        write(
            &dir.join("out/lib/b.js.map"),
            r#"{"version":3,"sources":["../../src/b.ts"],"mappings":"AAAA"}"#,
        );
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("out")), None, false);
        assert_eq!(
            maps.generated_remote_path(&dir.join("src/b.ts")).unwrap(),
            "lib/b.js"
        );
    }

    #[test]
    fn generated_source_root_changes_relative_name() {
        let dir = scratch("genroot");
        write(
            &dir.join("out/a.js.map"),
            r#"{"version":3,"file":"a.js","sources":["../src/a.ts"],"mappings":"AAAA"}"#,
        );
        let mut maps =
            SourceMaps::new(dir.clone(), Some(dir.join("out")), Some(dir.clone()), false);
        assert_eq!(
            maps.generated_remote_path(&dir.join("src/a.ts")).unwrap(),
            "out/a.js"
        );
        assert!(maps.original_position("out/a.js", pos(1, 0)).is_ok());
    }

    #[test]
    fn load_errors() {
        let dir = scratch("errors");
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("missing")), None, false);
        let err = maps.generated_remote_path(&dir.join("a.ts")).unwrap_err();
        assert!(
            err.0
                .starts_with("Failed to load source maps, invalid path sourceMapRoot:["),
            "{err}"
        );
        write(&dir.join("bad/a.js.map"), "{ nope");
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("bad")), None, false);
        let err = maps.generated_remote_path(&dir.join("a.ts")).unwrap_err();
        assert!(
            err.0.starts_with("Failed to load source maps at ["),
            "{err}"
        );
        assert!(
            err.0
                .contains("check that 'sourceMapRoot' is set correctly.\nInternal Error: ")
        );
        // malformed mappings are an error, never a panic, and are reported again on retry
        for bad in ["AAA", "!!!!", "AAAA;g", "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZ"] {
            write(
                &dir.join("bad/a.js.map"),
                &format!(r#"{{"version":3,"sources":["a.ts"],"mappings":"{bad}"}}"#),
            );
            let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("bad")), None, false);
            assert!(
                maps.generated_remote_path(&dir.join("a.ts")).is_err(),
                "{bad}"
            );
            assert!(
                maps.generated_remote_path(&dir.join("a.ts")).is_err(),
                "{bad}"
            );
        }
        write(
            &dir.join("bad/a.js.map"),
            r#"{"version":2,"sources":[],"mappings":""}"#,
        );
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("bad")), None, false);
        assert!(maps.generated_remote_path(&dir.join("a.ts")).is_err());
    }

    #[test]
    fn line_zero_is_an_error_not_a_panic() {
        let mut maps = esbuild_maps();
        let main = fixture_dir().join("src/main.ts");
        assert!(maps.generated_position(&main, pos(0, 0)).is_err());
        assert!(maps.original_position("main.js", pos(0, 0)).is_err());
    }

    #[test]
    fn clear_cache_reloads_maps() {
        let dir = scratch("reload");
        let map_path = dir.join("out/a.js.map");
        write(
            &map_path,
            r#"{"version":3,"file":"a.js","sources":["../src/a.ts"],"mappings":"AAAA"}"#,
        );
        let mut maps = SourceMaps::new(dir.clone(), Some(dir.join("out")), None, false);
        let a = dir.join("src/a.ts");
        assert_eq!(maps.generated_remote_path(&a).unwrap(), "a.js");
        write(
            &map_path,
            r#"{"version":3,"file":"renamed.js","sources":["../src/a.ts"],"mappings":"AAAA"}"#,
        );
        assert_eq!(
            maps.generated_remote_path(&a).unwrap(),
            "a.js",
            "cached until cleared"
        );
        maps.clear_cache();
        assert_eq!(maps.generated_remote_path(&a).unwrap(), "renamed.js");
    }

    #[test]
    fn module_maps_root_at_the_mapped_file_folder() {
        let dir = scratch("module");
        write(
            &dir.join("mods/lib.js.map"),
            r#"{"version":3,"file":"lib.js","sources":["lib.ts"],"mappings":"AAAA"}"#,
        );
        let mut maps = SourceMaps::for_module(dir.clone(), &dir.join("mods/lib.js"));
        assert_eq!(
            maps.generated_remote_path(&dir.join("mods/lib.ts"))
                .unwrap(),
            "lib.js"
        );
        assert_eq!(
            maps.original_position("lib.js", pos(1, 0)).unwrap().source,
            dir.join("mods/lib.ts")
        );
    }
}
