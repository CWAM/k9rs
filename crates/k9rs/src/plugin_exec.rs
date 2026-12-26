//! Running plugins (ADR-0006, Tier 0): inputs → variables → confirmation →
//! process.
//!
//! `k9rs-plugin` produces an argv-level [`CommandSpec`]; this module executes
//! it. Nothing here builds a shell string: `pipes:` stages are connected with OS
//! pipes. Processes are started through the [`Runner`] trait so tests can check
//! the argv without spawning anything.

use std::collections::BTreeMap;
use std::io::{BufRead, Read};
use std::process::{Child, Command, Stdio};
use std::sync::PoisonError;

use k9rs_plugin::{
    CommandSpec, InputKind, InputSpec, PluginEntry, Selection as PluginSelection, Vars,
    unsafe_shell_values, validate_inputs,
};
use k9rs_tui::{
    ConfirmDialog, DialogValue, FieldKind, FieldSpec, InputDialog, Selection, TypeNameDialog,
};

use crate::actions::{Io, Runtime, ViewCtx, suspended};
use crate::msg::UiCmd;

/// What a finished plugin process produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    /// Exit code of the last stage (`None` when killed by a signal).
    pub code: Option<i32>,
    /// stdout followed by stderr of the last stage.
    pub output: String,
}

/// Starts plugin processes.
pub trait Runner: Send + Sync {
    /// Run with the terminal's stdio (the TUI is suspended). Returns the exit
    /// code of the last stage.
    ///
    /// # Errors
    /// The process could not be started.
    fn foreground(&self, spec: &CommandSpec) -> std::io::Result<Option<i32>>;

    /// Run without a terminal, capturing the output.
    ///
    /// # Errors
    /// The process could not be started.
    fn background(&self, spec: &CommandSpec) -> std::io::Result<Captured>;
}

/// The real thing: [`std::process::Command`] with OS pipes between stages.
pub struct SystemRunner;

fn command(stage: &CommandSpec) -> Command {
    let mut c = Command::new(&stage.program);
    c.args(&stage.args).envs(stage.env.iter().cloned());
    c
}

/// Start every stage of `spec` (the plugin command, then its `pipes`), feeding
/// each stage's stdout into the next one's stdin. Returns the children in order.
fn spawn_chain(spec: &CommandSpec, capture: bool) -> std::io::Result<Vec<Child>> {
    let stages: Vec<&CommandSpec> = std::iter::once(spec).chain(&spec.pipes).collect();
    let mut children: Vec<Child> = Vec::new();
    let mut prev = None;
    for (i, st) in stages.iter().enumerate() {
        let last = i + 1 == stages.len();
        let mut c = command(st);
        // Background work is not the terminal's: a group of its own keeps the
        // ctrl-c sweep away from it (where there is no /proc, too).
        #[cfg(unix)]
        if capture {
            std::os::unix::process::CommandExt::process_group(&mut c, 0);
        }
        c.stdin(prev.take().map_or_else(
            || {
                if capture {
                    Stdio::null()
                } else {
                    Stdio::inherit()
                }
            },
            Stdio::from,
        ));
        c.stdout(if last && !capture {
            Stdio::inherit()
        } else {
            Stdio::piped()
        });
        c.stderr(if capture && last {
            Stdio::piped()
        } else if capture {
            Stdio::null()
        } else {
            Stdio::inherit()
        });
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(e) => {
                for ch in &mut children {
                    let _ = ch.kill();
                }
                return Err(std::io::Error::new(
                    e.kind(),
                    format!("cannot start `{}`: {e}", st.program),
                ));
            }
        };
        if !last {
            prev = child.stdout.take();
        }
        children.push(child);
    }
    Ok(children)
}

fn finish(mut children: Vec<Child>, capture: bool) -> std::io::Result<Captured> {
    let Some(mut last) = children.pop() else {
        return Ok(Captured {
            code: Some(0),
            output: String::new(),
        });
    };
    let mut output = String::new();
    if capture {
        // Drain both pipes (stderr on a thread) so a chatty child cannot block.
        let err = last.stderr.take();
        let t = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(mut e) = err {
                let _ = e.read_to_string(&mut s);
            }
            s
        });
        if let Some(mut out) = last.stdout.take() {
            let _ = out.read_to_string(&mut output);
        }
        output.push_str(&t.join().unwrap_or_default());
    }
    let status = last.wait()?;
    for mut c in children {
        let _ = c.wait();
    }
    Ok(Captured {
        code: status.code(),
        output,
    })
}

impl Runner for SystemRunner {
    fn foreground(&self, spec: &CommandSpec) -> std::io::Result<Option<i32>> {
        let code = finish(spawn_chain(spec, false)?, false)?.code;
        if code != Some(0) {
            // Let the user read the error before the TUI repaints over it.
            eprintln!(
                "\n`{}` exited with {}. Press Enter to return to k9rs.",
                spec.program,
                code.map_or_else(|| "a signal".to_owned(), |c| format!("status {c}"))
            );
            let _ = std::io::stdin().lock().read_line(&mut String::new());
        }
        Ok(code)
    }

    fn background(&self, spec: &CommandSpec) -> std::io::Result<Captured> {
        finish(spawn_chain(spec, true)?, true)
    }
}

fn field_for(spec: &InputSpec) -> FieldSpec {
    let kind = match &spec.kind {
        InputKind::String => FieldKind::Text,
        InputKind::Number => FieldKind::Number,
        InputKind::Bool => FieldKind::Bool,
        InputKind::Dropdown { options } => FieldKind::Dropdown(options.clone()),
    };
    let mut f = FieldSpec::new(&spec.name, &spec.label, kind);
    if let Some(d) = &spec.default {
        f = f.default_value(d);
    }
    if spec.required {
        f = f.required();
    }
    f
}

/// Is `entry` a shell `-c` plugin that pastes `$INPUT_*` into the script?
/// Input values are substituted verbatim (as in k9s), so a value like
/// `x; rm -rf ~` becomes part of the script.
pub fn shell_input_risk(entry: &PluginEntry) -> bool {
    let base = entry
        .plugin
        .command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default();
    let is_shell = matches!(
        base,
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "fish"
    );
    let dash_c = entry
        .plugin
        .args
        .iter()
        .any(|a| a.0.starts_with('-') && !a.0.starts_with("--") && a.0.contains('c'));
    let uses_input = entry
        .plugin
        .args
        .iter()
        .any(|a| a.0.to_ascii_uppercase().contains("INPUT_"));
    is_shell && dash_c && uses_input
}

/// The command line as shown in confirmations.
pub fn display_command(spec: &CommandSpec) -> String {
    std::iter::once(spec.program.as_str())
        .chain(spec.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Run plugin `name` against the selection `sel` of `ctx`'s view.
pub async fn run_plugin(ctx: &ViewCtx, rt: &Runtime, io: &Io, name: &str, sel: &Selection) {
    let Some(entry) = rt.plugins.get(name).cloned() else {
        return;
    };
    let Some(key) = &sel.key else { return };

    // 1. Inputs.
    let mut validated = BTreeMap::new();
    if !entry.inputs.is_empty() {
        let mut form = InputDialog::new(
            format!("Plugin {name}"),
            entry.inputs.iter().map(field_for).collect(),
        );
        if !entry.plugin.description.is_empty() {
            form = form.with_lines(vec![entry.plugin.description.clone()]);
        }
        let Some(DialogValue::Fields(fields)) = io.ask(form).await else {
            return;
        };
        let values: BTreeMap<String, String> = fields.into_iter().collect();
        match validate_inputs(&entry.inputs, &values) {
            Ok(v) => validated = v,
            Err(errs) => {
                let msg: Vec<String> = errs.iter().map(ToString::to_string).collect();
                return io.error(msg.join("; "));
            }
        }
    }

    // 2. Variables.
    let mut vars = Vars::from_selection(&PluginSelection {
        cluster: ctx.cluster.clone(),
        namespace: key.namespace.clone().unwrap_or_default(),
        name: key.name.clone(),
        pod: None,
        columns: sel.columns.clone(),
        filter: sel.filter.clone(),
        resource_group: ctx.gvr.group.clone(),
        resource_version: ctx.gvr.version.clone(),
        resource_name: ctx.gvr.resource.clone(),
    });
    vars.insert_inputs(&validated);
    if let Some((namespace, pod)) = &ctx.pod {
        vars.set("NAMESPACE", namespace);
        vars.set("POD", pod);
    }
    let Some(spec) = rt.plugins.command(name, &vars) else {
        return;
    };

    // 3. Warn once about unescaped input substitution into a shell script.
    if shell_input_risk(&entry)
        && rt
            .warned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned())
    {
        io.status(format!(
            "warning: plugin {name} substitutes inputs into a shell command unescaped"
        ));
    }

    // 4. Confirmation: dangerous plugins need the object's name typed, and a
    // shell script gets cluster values with shell syntax only if the user says.
    let mut lines = vec![display_command(&spec)];
    let risky = unsafe_shell_values(&entry, &vars);
    lines.extend(
        risky
            .iter()
            .map(|(name, value)| format!("warning: the shell will interpret ${name} = {value:?}")),
    );
    if spec.dangerous {
        let d = TypeNameDialog::new(format!("Dangerous plugin {name}"), lines, key.name.clone());
        if io.ask(d).await.is_none() {
            return;
        }
    } else if spec.needs_confirm || !risky.is_empty() {
        let d = ConfirmDialog::new(format!("Run plugin {name}?"), lines);
        if io.ask(d).await.is_none() {
            return;
        }
    }

    if spec.dangerous && !io.writable(ctx.read_only, &format!("plugin {name}")) {
        return;
    }

    // 5. Run. A long run must not hold the keyboard.
    io.idle();
    execute(rt, io, name, spec).await;
}

/// Run `spec` the way its flags say.
pub async fn execute(rt: &Runtime, io: &Io, name: &str, spec: CommandSpec) {
    let runner = rt.runner.clone();
    if spec.background {
        io.status(format!("plugin {name}: running in the background"));
        let overwrite = spec.overwrite_output;
        let res = tokio::task::spawn_blocking(move || runner.background(&spec)).await;
        match res {
            Ok(Ok(c)) => {
                if !c.output.is_empty() || overwrite {
                    io.ui(UiCmd::PushDetail {
                        title: format!("plugin {name}"),
                        text: c.output,
                    });
                }
                let code = c
                    .code
                    .map_or_else(|| "a signal".to_owned(), |c| c.to_string());
                io.status(format!("plugin {name} finished (exit {code})"));
            }
            Ok(Err(e)) => io.error(format!("plugin {name}: {e}")),
            Err(e) => io.error(format!("plugin {name} failed: {e}")),
        }
        return;
    }
    let res = suspended(rt.suspend.as_ref(), move || runner.foreground(&spec)).await;
    match res {
        Some(Ok(Some(0))) => io.status(format!("plugin {name} finished")),
        Some(Ok(code)) => io.error(format!(
            "plugin {name} exited with {}",
            code.map_or_else(|| "a signal".to_owned(), |c| format!("status {c}"))
        )),
        Some(Err(e)) => io.error(format!("plugin {name}: {e}")),
        None => io.error("the terminal could not be suspended"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_config::k9s::Plugins;
    use k9rs_plugin::PluginSet;

    fn set(yaml: &str) -> PluginSet {
        let plugins: Plugins = serde_saphyr::from_str(yaml).unwrap();
        PluginSet::from_config(&plugins, &[]).0
    }

    #[test]
    fn shell_input_substitution_is_detected() {
        let s = set(r"
plugins:
  risky:
    shortCut: Ctrl-T
    scopes: [all]
    command: bash
    args: [-c, 'echo $INPUT_MSG']
    inputs: [{name: msg, type: string}]
  safe:
    shortCut: Ctrl-Y
    scopes: [all]
    command: echo
    args: ['$INPUT_MSG']
    inputs: [{name: msg, type: string}]
  noinput:
    shortCut: Ctrl-U
    scopes: [all]
    command: sh
    args: [-c, 'echo $NAME']
");
        assert!(shell_input_risk(s.get("risky").unwrap()));
        assert!(!shell_input_risk(s.get("safe").unwrap()));
        assert!(!shell_input_risk(s.get("noinput").unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn pipes_connect_with_os_pipes_and_no_shell() {
        let mut spec = CommandSpec::stage("printf".into(), vec!["b\\na\\nc\\n".into()]);
        spec.pipes = vec![CommandSpec::stage("sort".into(), vec!["-r".into()])];
        let out = SystemRunner.background(&spec).unwrap();
        assert_eq!(out.code, Some(0));
        assert_eq!(out.output, "c\nb\na\n");
        // Shell metacharacters stay literal arguments.
        let lit = CommandSpec::stage("echo".into(), vec!["a;b|$HOME".into()]);
        assert_eq!(SystemRunner.background(&lit).unwrap().output, "a;b|$HOME\n");
    }

    #[cfg(unix)]
    #[test]
    fn background_runs_report_output_exit_code_and_a_missing_program() {
        let spec = CommandSpec::stage(
            "sh".into(),
            vec!["-c".into(), "echo out; echo err >&2; exit 3".into()],
        );
        let out = SystemRunner.background(&spec).unwrap();
        assert_eq!(out.code, Some(3));
        assert!(out.output.contains("out") && out.output.contains("err"));
        let spec = CommandSpec::stage("definitely-not-a-program-xyz".into(), vec![]);
        let e = SystemRunner.background(&spec).unwrap_err();
        assert!(e.to_string().contains("definitely-not-a-program-xyz"));
    }

    /// SEC-6: the sweep signals k9rs's process group only.
    #[cfg(target_os = "linux")]
    #[test]
    fn background_runs_leave_the_process_group() {
        let pgrp = "cut -d' ' -f5 /proc/$$/stat";
        let spec = CommandSpec::stage("sh".into(), vec!["-c".into(), pgrp.into()]);
        let child = SystemRunner.background(&spec).unwrap().output;
        let ours = std::fs::read_to_string("/proc/self/stat").unwrap();
        let ours = ours.rsplit_once(')').unwrap().1.split_whitespace().nth(2);
        assert_ne!(Some(child.trim()), ours);
    }

    #[test]
    fn input_specs_map_to_dialog_fields() {
        let s = set(r"
plugins:
  p:
    shortCut: Ctrl-T
    scopes: [all]
    command: echo
    inputs:
      - {name: n, type: number, required: true, default: '3'}
      - {name: d, type: dropdown, options: [a, b]}
      - {name: b, type: bool}
");
        let f: Vec<FieldSpec> = s.get("p").unwrap().inputs.iter().map(field_for).collect();
        assert_eq!(f[0].kind, FieldKind::Number);
        assert!(f[0].required);
        assert_eq!(f[0].default, "3");
        assert_eq!(f[1].kind, FieldKind::Dropdown(vec!["a".into(), "b".into()]));
        assert_eq!(f[2].kind, FieldKind::Bool);
    }
}
