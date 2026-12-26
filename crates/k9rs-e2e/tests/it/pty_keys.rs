//! PTY tests for key bindings and commands: `keymap.yaml`, `--keymap`, the
//! k9s keys, aliases, hot keys and plugins.
#![cfg(unix)]

use std::path::PathBuf;

use crate::util::start;
use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::Options;

const ESC: &str = "\x1b";

const KEYMAP: &str = "table:\n  yaml: shift-z\n  delete: y\n  edit: ctrl-k\n";

#[test]
fn the_emacs_preset_and_display_flags() {
    let args = &["--keymap", "emacs", "--crumbsless"];
    let Some(mut s) = start(Options::default(), &[], args) else {
        return;
    };
    // `ctrl-n` moves instead of creating; `ctrl-s` searches.
    s.term.send("\x0e");
    s.term.send("y");
    s.term.expect("name: db-0");
    s.term.send(ESC);
    s.term.expect("done-x7k2p");
    s.term.send("\x13web\r");
    s.term.expect_gone("done-x7k2p");
}

#[test]
fn a_remapped_key_triggers_its_action() {
    let Some(mut s) = start(Options::default(), &[("keymap.yaml", KEYMAP)], &[]) else {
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
    s.term.send(ESC);
    s.term.expect_gone("Cancel");
    // `Z` shows the YAML.
    s.term.send("Z");
    s.term.expect("apiVersion");
    s.term.send(ESC);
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
    let mut home = PathBuf::new();
    let Some(mut s) = Session::start_with(Options::default(), &[], |h| {
        h.clone_into(&mut home);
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
    // Keys that act on an object do nothing on a help row.
    s.term.send("ydl?");
    s.term.expect_gone("open a resource list");
    let screen = s.term.screen();
    assert!(!screen.contains("is gone"), "{screen}");
    // `-` goes to the previous view and back.
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("-");
    s.term.expect("RESTARTS");
    s.term.send("-");
    s.term.expect("UP-TO-DATE");
    // ctrl-s saves the table (once its rows are there: the header comes first).
    s.term.expect("web ");
    s.term.send("\x13");
    s.term.expect("saved ");
    let dir = home.join("state/k9rs/screen-dumps/k9rs-fake/k9rs-fake");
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
fn aliases_and_hot_keys_run_commands() {
    let files = &[
        (
            "aliases.yaml",
            "aliases:\n  cl: pods -l app=crashloop\n  cl2: cl default\n",
        ),
        (
            "hotkeys.yaml",
            "hotKeys:\n  dp:\n    shortCut: Shift-1\n    description: my-deployments\n    command: ':deploy'\n    keepHistory: true\n  age:\n    shortCut: Shift-A\n    override: true\n    command: svc\n  bad:\n    shortCut: Ctrl-D\n    command: pods\n",
        ),
    ];
    let Some(mut s) = start(Options::default(), files, &[]) else {
        return;
    };
    s.term
        .expect("hotkeys not bound: bad (Ctrl-D): key is taken");
    s.term.expect("<shift-1> my-deployments");
    s.term.send("!"); // shift-1
    s.term.expect("UP-TO-DATE");
    s.term.send("q"); // keepHistory: the pods are still below
    s.term.expect("crashloop");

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
    s.term.send(":pods\r");
    s.term.expect("db-0");

    // Shift-A sorts by age unless a hot key overrides it.
    s.term.send("A");
    s.term.expect("CLUSTER-IP");
    s.term.send("q"); // no keepHistory: nothing below, so this quits
    assert!(s.term.wait_exit(WAIT).is_some(), "{}", s.term.screen());
}

#[test]
fn plugins_bind_their_keys_per_view() {
    let plugins = "plugins:\n\
        \x20 mine: {shortCut: y, override: true, scopes: [pods], background: true, command: echo, args: [override-ran, $NAME]}\n\
        \x20 shy: {shortCut: d, scopes: [pods], command: echo}\n\
        \x20 sort: {shortCut: Shift-N, override: true, scopes: [pods], background: true, command: echo, args: [sort-key-taken]}\n\
        \x20 peek: {shortCut: Ctrl-T, description: peek-inside, scopes: [containers], background: true, command: echo, args: [ran-for, $NAMESPACE, $POD, $NAME]}\n";
    let Some(mut s) = start(Options::default(), &[("plugins.yaml", plugins)], &[]) else {
        return;
    };
    s.term
        .expect("plugin skipped, its key is built in: shy (d)");
    s.term.send("/crash\r");
    s.term.expect_gone("pending-pod");
    // `override` takes a built-in key, a sort key included.
    s.term.send("y");
    s.term.expect("override-ran crashloop");
    s.term.send("q");
    s.term.expect_gone("override-ran");
    s.term.send("N");
    s.term.expect("sort-key-taken");
    s.term.send("q");
    s.term.expect_gone("sort-key-taken");
    // Without it the built-in wins.
    s.term.send("d");
    s.term.expect("Containers:");
    s.term.send(ESC);
    s.term.expect_gone("Containers:");
    // Container views offer their plugins.
    s.term.send("\r");
    s.term.expect("busybox:1.36");
    s.term.expect("peek-inside");
    s.term.send("\x14"); // ctrl-t
    s.term.expect("ran-for default crashloop fail");
}
