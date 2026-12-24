//! Rex sessions, driven through the `rex` command.
//!
//! Three things differ from the other multiplexers. Rex has no terminal client, so
//! "attach" asks the Rex app to show the session and then waits for it to end, as
//! `workon -w` cleans up when attach returns. Session names are labels, which Rex
//! matches without case and does not keep unique, so workon matches them itself and
//! passes session ids. A session whose terminals have all exited stays listed with
//! nothing in it, and counts as not running.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use vcs_runner::Cmd;

use super::{last_lines, panes, run, Open};

/// How long a just-opened app has to connect to the server.
const APP_CONNECT_LIMIT: Duration = Duration::from_secs(20);

const APP_BUNDLE: &str = "com.superlogical.rex";

pub struct Rex;

impl Rex {
    fn cmd(&self) -> Cmd {
        // Without a target, `rex` acts on the block it was run from.
        Cmd::new("rex").env_remove("REX_BLOCK").timeout(Duration::from_secs(15))
    }

    fn json(&self, args: &[&str]) -> Result<Value> {
        let out = run(self.cmd().args(args))?;
        serde_json::from_str(&out.stdout_lossy()).with_context(|| format!("rex {args:?} did not print JSON"))
    }

    /// Ids of every session labelled exactly `name`.
    fn named(&self, name: &str) -> Result<Vec<String>> {
        Ok(sessions(&self.json(&["ls", "--json"])?)
            .into_iter()
            .filter(|(_, label)| label == name)
            .map(|(id, _)| id)
            .collect())
    }

    fn has_terminal(&self, id: &str) -> Result<bool> {
        Ok(has_blocks(&self.json(&["block", "ls", "-s", id, "--json"])?))
    }

    fn live(&self, name: &str) -> Result<Option<String>> {
        for id in self.named(name)? {
            if self.has_terminal(&id)? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    fn require_live(&self, name: &str) -> Result<String> {
        self.live(name)?.ok_or_else(|| anyhow!("session '{name}' is not running"))
    }

    fn remove(&self, id: &str) -> Result<()> {
        run(self.cmd().args(["session", "kill", id]))?;
        Ok(())
    }

    /// Select the session in the Rex app on this machine, opening the app when it
    /// is not connected. The client is always named, so the owner's other apps (a
    /// phone, say) are never switched.
    fn show(&self, name: &str, id: &str) -> Result<()> {
        let session = format!("session_id={id}");
        let start = Instant::now();
        let mut opened = false;
        loop {
            let waiting = start.elapsed() < APP_CONNECT_LIMIT;
            let failure = match local_app(&self.json(&["client", "ls", "--json"])?) {
                Some(client) => {
                    let select = self.cmd().args(["-C", &client, "do", "session.select", &session]);
                    let Err(err) = select.run() else { return Ok(()) };
                    let connecting = err.stderr().is_some_and(|text| text.contains("no app client is connected"));
                    (!connecting || !waiting).then(|| anyhow::Error::from(err))
                }
                None => {
                    if !opened && cfg!(target_os = "macos") {
                        run(Cmd::new("open").args(["-b", APP_BUNDLE]).timeout(Duration::from_secs(15)))?;
                        opened = true;
                    }
                    (!waiting).then(|| anyhow!("no Rex app on this machine is connected"))
                }
            };
            if let Some(err) = failure {
                return Err(err.context(format!(
                    "Rex did not show session '{name}', which is still running. \
                     Turn on Remote Control under General in the Rex app's settings and try again."
                )));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Block while the session has a terminal. A server that cannot be asked is an
    /// error: it is no proof that the session ended.
    fn wait_for_end(&self, id: &str) -> Result<()> {
        loop {
            let listing = self.cmd().args(["block", "ls", "-s", id, "--json", "--autostart=false"]).run();
            match listing {
                Ok(out) => {
                    let value: Value = serde_json::from_str(&out.stdout_lossy()).context("rex block ls")?;
                    if !has_blocks(&value) {
                        return self.remove(id);
                    }
                }
                Err(err) if err.stderr().is_some_and(|text| text.contains("not found")) => return Ok(()),
                Err(err) => return Err(err.into()),
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

impl super::Multiplexer for Rex {
    fn exists(&self, name: &str) -> Result<bool> {
        Ok(self.live(name)?.is_some())
    }

    fn list(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for (id, label) in sessions(&self.json(&["ls", "--json"])?) {
            if self.has_terminal(&id)? {
                names.push(label);
            }
        }
        Ok(names)
    }

    fn ensure(&self, open: &Open<'_>) -> Result<()> {
        for id in self.named(open.name)? {
            if self.has_terminal(&id)? {
                return Ok(());
            }
            self.remove(&id)?;
        }
        let mut leaves = panes::leaves(open.layout)?;
        if leaves.is_empty() {
            leaves.push(panes::Leaf::shell());
        }
        let focused = panes::focused_index(&leaves);
        let env = env_args(open.extra_env, open.clear);
        let mut first_block = String::new();
        for (index, leaf) in leaves.iter().enumerate() {
            if index == 0 {
                let out = run(self.cmd().args(new_args(open.name, open.dir, &env, leaf)))?;
                if leaves.len() > 1 {
                    first_block = block_of_new(&out.stdout_lossy())?;
                }
            } else {
                run(self.cmd().args(split_args(&first_block, open.dir, &env, leaf, index == focused)))?;
            }
        }
        Ok(())
    }

    fn send_once(&self, name: &str, text: &str) -> Result<()> {
        let id = self.require_live(name)?;
        // With no text `rex send` reads stdin.
        if !text.is_empty() {
            run(self.cmd().args(["send", "-s", &id, "--", text]))?;
        }
        run(self.cmd().args(["send-key", "-s", &id, "enter"]))?;
        Ok(())
    }

    fn history(&self, name: &str, lines: usize) -> Result<String> {
        let id = self.require_live(name)?;
        let out = run(self.cmd().args(["capture", "-s", &id, "--trim", "--unwrap"]))?;
        Ok(last_lines(&out.stdout_lossy(), lines))
    }

    fn kill(&self, name: &str) -> Result<()> {
        for id in self.named(name)? {
            self.remove(&id)?;
        }
        Ok(())
    }

    fn attach(&self, name: &str, _dir: &Path) -> Result<()> {
        let id = self.require_live(name)?;
        self.show(name, &id)?;
        eprintln!("Session '{name}' is open in Rex. workon returns when the session ends.");
        self.wait_for_end(&id)
    }
}

/// `(id, label)` of each session in `rex ls --json`.
fn sessions(listing: &Value) -> Vec<(String, String)> {
    let Some(all) = listing["sessions"].as_array() else { return Vec::new() };
    all.iter()
        .filter_map(|session| {
            let id = session["session_id"].as_str()?;
            Some((id.to_string(), session["label"].as_str().unwrap_or_default().to_string()))
        })
        .collect()
}

/// The id of the Rex app running on this machine, from `rex client ls --json`. Apps
/// elsewhere reach the server over the network, not its Unix socket.
fn local_app(listing: &Value) -> Option<String> {
    listing["clients"]
        .as_array()?
        .iter()
        .find(|client| client["info"]["kind"] == "app" && client["principal"]["transport"] == "unix")
        .and_then(|client| client["client_id"].as_str())
        .map(str::to_string)
}

fn has_blocks(listing: &Value) -> bool {
    listing["blocks"].as_array().is_some_and(|blocks| !blocks.is_empty())
}

fn block_of_new(stdout: &str) -> Result<String> {
    let value: Value = serde_json::from_str(stdout).context("rex new did not print JSON")?;
    match value["initial_windows"][0]["block_ids"][0].as_str() {
        Some(id) => Ok(id.to_string()),
        None => bail!("rex new did not name the terminal it created"),
    }
}

/// Rex saves these with the terminal. A cleared name is an empty assignment.
fn env_args(extra: &HashMap<String, String>, clear: &[String]) -> Vec<String> {
    let mut pairs: Vec<String> = extra.iter().map(|(key, value)| format!("{key}={value}")).collect();
    pairs.extend(clear.iter().filter(|key| !extra.contains_key(*key)).map(|key| format!("{key}=")));
    pairs.sort();
    pairs.into_iter().flat_map(|pair| ["--env".to_string(), pair]).collect()
}

/// A pane command reads the shell's interactive startup files, so it sees the
/// same `PATH` as one typed at a prompt.
fn command_args(leaf: &panes::Leaf) -> Vec<String> {
    let Some(program) = &leaf.program else { return Vec::new() };
    let mut args = vec!["--interactive".to_string(), "--".to_string(), program.clone()];
    args.extend(leaf.args.iter().cloned());
    args
}

fn new_args(name: &str, dir: &Path, env: &[String], leaf: &panes::Leaf) -> Vec<String> {
    let mut args = vec!["new".to_string(), name.to_string(), "--json".to_string()];
    args.push("--cwd".to_string());
    args.push(dir.display().to_string());
    args.extend_from_slice(env);
    args.extend(command_args(leaf));
    args
}

fn split_args(anchor: &str, dir: &Path, env: &[String], leaf: &panes::Leaf, focus: bool) -> Vec<String> {
    let mut args = vec!["split".to_string(), "-b".to_string(), anchor.to_string(), format!("--focus={focus}")];
    args.push("--cwd".to_string());
    args.push(dir.display().to_string());
    args.extend_from_slice(env);
    args.extend(command_args(leaf));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_session_has_a_label_a_directory_and_no_command() {
        let args = new_args("demo", Path::new("/work"), &[], &panes::Leaf::shell());
        assert_eq!(args, ["new", "demo", "--json", "--cwd", "/work"]);
    }

    #[test]
    fn a_later_pane_splits_the_first_and_keeps_its_command() {
        let leaf = panes::Leaf { program: Some("claude".into()), args: vec!["--resume".into()], focus: true };
        let env = env_args(&HashMap::from([("B".to_string(), "2".to_string())]), &["A".to_string(), "B".to_string()]);
        assert_eq!(
            split_args("block:1", Path::new("/work"), &env, &leaf, true),
            [
                "split",
                "-b",
                "block:1",
                "--focus=true",
                "--cwd",
                "/work",
                "--env",
                "A=",
                "--env",
                "B=2",
                "--interactive",
                "--",
                "claude",
                "--resume"
            ]
        );
    }

    #[test]
    fn listings_read_ids_labels_and_blocks() {
        let listing: Value =
            serde_json::from_str(r#"{"sessions":[{"session_id":"session:1","label":"demo"},{"label":"x"}]}"#).unwrap();
        assert_eq!(sessions(&listing), [("session:1".to_string(), "demo".to_string())]);
        assert!(!has_blocks(&serde_json::json!({"blocks": []})));
        assert!(has_blocks(&serde_json::json!({"blocks": [{}]})));
        assert_eq!(block_of_new(r#"{"initial_windows":[{"block_ids":["block:1"]}]}"#).unwrap(), "block:1");
        assert!(block_of_new("{}").is_err());
    }
}
