//! synth -> check -> stats -> dump, through the binary, on a trace made of our own data.

use std::path::Path;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tessera-trace")).args(args).env_remove("TESSERA_DATA_DIR").output().expect("the tool runs")
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn make(dir: &Path) -> String {
    let file = dir.join("synthetic.tess");
    let path = file.to_str().expect("utf-8 path").to_string();
    let o = run(&["synth", &path]);
    assert!(o.status.success(), "synth: {}{}", text(&o), String::from_utf8_lossy(&o.stderr));
    path
}

#[test]
fn synth_then_check_then_stats() {
    let dir = tempfile::tempdir().unwrap();
    let path = make(dir.path());

    let o = run(&["check", &path]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("ok,"), "{}", text(&o));

    let o = run(&["stats", &path]);
    assert!(o.status.success(), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("6 direct"), "{t}");
    assert!(t.contains("6 recordings"), "{t}");
    assert!(t.contains("3 presents"), "{t}");
    assert!(t.contains("2 containers"), "{t}");
    assert!(t.contains("DrawInstanced"), "{t}");
    // Frame 0 and three frames of two draws each.
    assert!(t.lines().filter(|l| l.trim_start().starts_with(['1', '2', '3']) && l.contains(" 2 ")).count() >= 3, "{t}");
}

#[test]
fn dump_prints_records_and_no_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = make(dir.path());

    let o = run(&["dump", &path]);
    assert!(o.status.success());
    let t = text(&o);
    assert!(t.contains("shaders: 2"), "{t}");
    assert!(t.contains("stage 1"), "{t}");
    assert!(!t.contains("synthetic vertex stage"), "shader bytes must not be printed");

    let o = run(&["dump", &path, "--frame", "1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let t = text(&o);
    assert!(t.contains("Execute"), "{t}");
    assert!(t.contains("Present"), "{t}");
    assert!(t.contains("recording 1"), "{t}");
    assert!(t.contains("DrawInstanced"), "{t}");

    let o = run(&["dump", &path, "--frame", "2"]);
    assert!(text(&o).contains("epoch 1"), "{}", text(&o));

    let o = run(&["dump", &path, "--list", "2"]);
    let t = text(&o);
    assert!(t.contains("SetGraphicsRoot32BitConstant"), "{t}");
    assert!(!t.contains("RSSetViewports"), "{t}");
}

#[test]
fn a_damaged_file_fails_check_with_an_offset() {
    let dir = tempfile::tempdir().unwrap();
    let path = make(dir.path());
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 0x40;
    std::fs::write(&path, &bytes).unwrap();
    let o = run(&["check", &path]);
    assert!(!o.status.success());
    assert!(text(&o).contains("damage: at byte"), "{}", text(&o));
}

#[test]
fn a_cut_file_and_a_foreign_file_fail() {
    let dir = tempfile::tempdir().unwrap();
    let path = make(dir.path());
    let bytes = std::fs::read(&path).unwrap();
    let cut = dir.path().join("cut.tess");
    std::fs::write(&cut, &bytes[..bytes.len() - 64]).unwrap();
    assert!(!run(&["check", cut.to_str().unwrap()]).status.success());
    let foreign = dir.path().join("foreign.tess");
    std::fs::write(&foreign, vec![7u8; 4096]).unwrap();
    let o = run(&["check", foreign.to_str().unwrap()]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("bad magic"));
}
