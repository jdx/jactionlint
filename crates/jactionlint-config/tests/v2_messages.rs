//! The messages about config files match the ones of v2, recorded in `v2/config_messages.rs`.

mod v2 {
    pub mod config_messages;
}

use jactionlint_core::gofmt::go_quote;

#[test]
fn config_messages_match_v2() {
    let dir = std::env::temp_dir().join(format!("jal-config-v2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = Vec::new();
    for (i, (src, want)) in v2::config_messages::CASES.iter().enumerate() {
        if src.contains("extends") {
            continue; // the paths in the messages are relative to the directory of v2's run
        }
        let path = dir.join(format!("c{i:03}.yml"));
        std::fs::write(&path, src).unwrap();
        let path = path.to_str().unwrap();
        let have = match jactionlint_config::read_config_file(path) {
            Err(e) => e.message,
            Ok(c) => c.deprecations.iter().map(|d| format!("warning: {d}")).collect::<Vec<_>>().join("\n"),
        };
        let want = want.replace("{path}", &go_quote(path));
        if have != want {
            failures.push(format!("{src:?}\n  want: {want}\n  have: {have}"));
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
