//! PTY tests for key bindings and commands: `keymap.yaml`, `--keymap`, the
//! k9s keys, the command grammar, aliases and the palette.
#![cfg(unix)]

use std::path::Path;

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;

/// Start k9rs with files in its config directory and wait for the pods.
fn start(files: &[(&str, &str)], args: &[&str]) -> Option<Session> {
    let s = Session::start_with(Options::default(), args, |home: &Path| {
        let dir = home.join("config").join("k9rs");
        std::fs::create_dir_all(&dir).expect("config dir");
        for (name, text) in files {
            std::fs::write(dir.join(name), text).expect("write config");
        }
        Vec::new()
    })?;
    s.term.expect("crashloop");
    Some(s)
}

const KEYMAP: &str = "table:\n  yaml: shift-z\n  delete: y\n  edit: ctrl-k\n";

#[test]
fn the_emacs_preset_and_display_flags() {
    let Some(mut s) = start(&[], &["--keymap", "emacs", "--crumbsless"]) else {
        return;
    };
    // `ctrl-n` moves instead of creating; `ctrl-s` searches.
    s.term.send("\x0e");
    s.term.send("y");
    s.term.expect("name: db-0");
    s.term.send("\x1b");
    s.term.expect("done-x7k2p");
    s.term.send("\x13web\r");
    s.term.expect_gone("done-x7k2p");
}

#[test]
fn a_remapped_key_triggers_its_action() {
    let Some(mut s) = start(&[("keymap.yaml", KEYMAP)], &[]) else {
        return;
    };
    // The conflicting entry was announced and the footer names the new key.
    s.term.expect("1 config warning");
    s.term.expect("<y> delete");
    s.term.send("/crashloop\r");
    s.term.expect("/crashloop");
    // `y` now asks to delete.
    s.term.send("y");
    s.term.expect("Delete");
    s.term.send("\x1b");
    s.term.expect_gone("Cancel");
    // `Z` shows the YAML.
    s.term.send("Z");
    s.term.expect("apiVersion");
    s.term.send("\x1b");
    s.term.expect_gone("apiVersion");
    s.term.send("?");
    s.term.expect(":pods,svc");
    s.term.send("/selected row\r");
    s.term.expect("shift-z / d");
    s.term.send("?");
    s.term.expect_gone("shift-z / d");
    s.term.send(":warnings\r");
    s.term.expect("`ctrl-k` is already `kill`");
}
