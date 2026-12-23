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

#[test]
fn the_k9s_keys() {
    let dumps = std::sync::Arc::new(std::sync::Mutex::new(std::path::PathBuf::new()));
    let seen = dumps.clone();
    let Some(mut s) = Session::start_with(Options::default(), &[], move |home: &Path| {
        *seen.lock().expect("lock") = home.join("state").join("k9rs").join("screen-dumps");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    // ctrl-z: only the unhealthy pods, and back.
    s.term.send("\x1a");
    s.term.expect("[faults only]");
    s.term.expect_gone("db-0");
    s.term.send("\x1a");
    s.term.expect("db-0");
    // ctrl-e and ctrl-g.
    s.term.send("\x05");
    s.term.expect_gone("Context:");
    s.term.send("\x05");
    s.term.expect("Context:");
    // ctrl-a opens the aliases and closes them.
    s.term.send("\x01");
    s.term.expect("ALIASES");
    s.term.send("\x01");
    s.term.expect_gone("ALIASES");
    s.term.send("?");
    s.term.expect("open a resource list");
    s.term.send("?");
    s.term.expect_gone("open a resource list");
    // `-` goes to the previous view and back.
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("-");
    s.term.expect("RESTARTS");
    s.term.send("-");
    s.term.expect("UP-TO-DATE");
    // ctrl-s saves the table.
    s.term.send("\x13");
    s.term.expect("saved ");
    let root = dumps.lock().expect("lock").clone();
    let dir = root.join("k9rs-fake").join("k9rs-fake");
    let file = std::fs::read_dir(&dir)
        .expect("dump dir")
        .find_map(Result::ok)
        .expect("a dump")
        .path();
    let name = file
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with("deployments-default-"), "{name}");
    assert_eq!(
        file.extension(),
        Some(std::ffi::OsStr::new("csv")),
        "{name}"
    );
    let csv = std::fs::read_to_string(&file).expect("csv");
    assert!(csv.starts_with("NAME,") && csv.contains("\nweb,"), "{csv}");
}

#[test]
fn aliases_with_arguments_and_arguments_in_any_order() {
    let aliases = "aliases:\n  cl: pods -l app=crashloop\n  cl2: cl default\n";
    let Some(mut s) = start(&[("aliases.yaml", aliases)], &[]) else {
        return;
    };
    // An alias of an alias with arguments.
    s.term.send(":cl2\r");
    s.term.expect_gone("db-0");
    s.term.expect("crashloop");
    s.term.send(":pods\r");
    s.term.expect("db-0");
    // The filter does not swallow the selector typed after it.
    s.term.send(":pods /o -l app=crashloop\r");
    s.term.expect("pods(default) /o");
    s.term.expect_gone("db-0");
}

#[test]
fn the_palette_and_tab_completion_offer_every_command() {
    let Some(mut s) = start(&[], &[]) else {
        return;
    };
    s.term.send("\x10");
    s.term.expect("Command palette");
    s.term.send("pulses");
    s.term.expect("live cluster health tiles");
    s.term.send("\x1b");
    s.term.expect_gone("live cluster health tiles");
    // A command that needs arguments is typed into the prompt.
    s.term.send("\x10");
    s.term.expect("Command palette");
    s.term.send("apply");
    s.term.expect("server-side apply a manifest");
    s.term.send("\r");
    s.term.expect(":apply");
    s.term.send("\x1b");
    s.term.send(":appl\t");
    s.term.expect(":apply");
}

#[test]
fn hot_keys_are_in_the_footer() {
    let hotkeys = "hotKeys:\n  deployments:\n    shortCut: Shift-1\n    description: Deploys\n    command: ':deploy'\n";
    let Some(mut s) = start(&[("hotkeys.yaml", hotkeys)], &[]) else {
        return;
    };
    s.term.expect("<shift-1> Deploys");
    s.term.send("!");
    s.term.expect("UP-TO-DATE");
}
