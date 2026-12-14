//! Linux proxy lifecycle regressions (louiselm-xq6c / daa-eyj2).
//!
//! The live Codex tree in Session codex/01a07af7-74e1-7cb3-a89d-6549dad3ce23
//! contained tool descendants with independent process groups and sessions.
//! This fixture models that topology, not any assumed ACP frame sequence.

use std::io::{self, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::{TempRoot, fixture_binary, proxy_binary};

struct Tree {
    root: TempRoot,
    client: Child,
}

impl Tree {
    fn start() -> io::Result<Self> {
        Self::start_with_inherited_stdin(false)
    }

    fn start_with_inherited_stdin(keep_stdin: bool) -> io::Result<Self> {
        let root = TempRoot::new("tree");
        std::fs::create_dir_all(root.path())?;
        let mut command = Command::new(fixture_binary());
        if keep_stdin {
            command.env("ACP_PROXY_TREE_HOLD_STDIN", "1");
        }
        let client = command
            .arg(proxy_binary())
            .env("ACP_PROXY_TREE_ROLE", "client")
            .env("ACP_PROXY_TREE_PIDS", root.path().join("pids"))
            .env("ACP_PROXY_TREE_LOGS", root.path().join("logs"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let tree = Self { root, client };
        let count = if keep_stdin { 6 } else { 5 };
        assert!(
            wait_until(|| tree.pids().len() == count),
            "tree did not start"
        );
        Ok(tree)
    }

    fn pids(&self) -> Vec<(String, u32)> {
        std::fs::read_to_string(self.root.path().join("pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (role, pid) = line.split_once(' ')?;
                Some((role.to_string(), pid.parse().ok()?))
            })
            .collect()
    }

    fn pid(&self, role: &str) -> u32 {
        match self.pids().into_iter().find(|(name, _)| name == role) {
            Some((_, pid)) => pid,
            None => unreachable!("missing {role} pid"),
        }
    }

    fn assert_descendants_gone(&self) {
        assert!(
            wait_until(|| self
                .pids()
                .iter()
                .filter(|(role, _)| role != "client" && role != "holder")
                .all(|(_, pid)| !alive(*pid))),
            "proxy descendants survived: {:?}",
            self.pids()
                .into_iter()
                .filter(|(_, pid)| alive(*pid))
                .collect::<Vec<_>>()
        );
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // A directly held proxy can still reap its Agent and any remaining
        // sleepers on EOF, including when a live-session assertion failed.
        if self.client.stdin.take().is_some()
            && wait_until(|| self.client.try_wait().is_ok_and(|status| status.is_some()))
            && self.pids().iter().all(|(_, pid)| !alive(*pid))
        {
            return;
        }
        // Failure cleanup targets only PIDs recorded by this fixture; never
        // discover or kill another editor's Sessions by name or process group.
        for (_, pid) in self.pids().into_iter().rev() {
            if alive(pid) {
                let _ = signal(pid, "KILL");
            }
        }
        // The controller may already have exited or been reaped by the test.
        let _ = self.client.kill();
        let _ = self.client.wait();
    }
}

fn signal(pid: u32, name: &str) -> io::Result<()> {
    let status = Command::new("kill")
        .args(["-s", name, "--", &pid.to_string()])
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("fixture signal failed"))
    }
}

/// Whether `pid` names a process that has not yet exited.
///
/// The kernel keeps `/proc/<pid>` until someone reaps the exit status, so
/// testing that directory for existence reports an exited-but-unreaped process
/// as alive. Two of these tests kill the proxy's parent, which leaves nobody to
/// reap the proxy: it is then reparented to the nearest subreaper, and stays a
/// zombie for as long as that subreaper declines to collect it. Under an
/// ancestry that reaps promptly — a container whose PID 1 is the reaper — the
/// zombie window is too short to see, which is why this passed in CI and failed
/// on a developer machine (daa-vh77). Read the state field instead.
fn alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // The comm field is parenthesised and may itself contain spaces and
    // parentheses, so the state is the first token after the final ')'.
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return false;
    };
    !matches!(rest.split_whitespace().next(), None | Some("Z"))
}

fn wait_until(mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn client_death_reaps_detached_descendants_without_touching_another_session() -> io::Result<()> {
    let mut killed = Tree::start()?;
    let neighbor = Tree::start()?;
    killed.client.kill()?;
    killed.client.wait()?;
    killed.assert_descendants_gone();
    assert!(neighbor.pids().iter().all(|(_, pid)| alive(*pid)));
    Ok(())
}

#[test]
fn proxy_termination_reaps_detached_descendants() -> io::Result<()> {
    let tree = Tree::start()?;
    signal(tree.pid("proxy"), "TERM")?;
    tree.assert_descendants_gone();
    Ok(())
}

#[test]
fn parent_death_does_not_depend_on_client_stdin_reaching_eof() -> io::Result<()> {
    let mut tree = Tree::start_with_inherited_stdin(true)?;
    tree.client.kill()?;
    tree.client.wait()?;
    tree.assert_descendants_gone();
    assert!(
        alive(tree.pid("holder")),
        "the unrelated pipe holder must survive"
    );
    Ok(())
}

#[test]
fn wrapped_agent_exit_reaps_descendants_that_hold_its_output_open() -> io::Result<()> {
    let tree = Tree::start()?;
    signal(tree.pid("agent"), "KILL")?;
    tree.assert_descendants_gone();
    Ok(())
}

#[test]
fn live_proxy_reaps_adopted_exits_and_preserves_agent_status() -> io::Result<()> {
    let root = TempRoot::new("live-reap");
    std::fs::create_dir_all(root.path())?;
    // The Agent waits for an intermediate shell, then stays on stdin. Its
    // two sleeping grandchildren become direct children of the subreaper.
    let client = Command::new(proxy_binary())
        .arg("--log-root")
        .arg(root.path().join("logs"))
        .args([
            "--",
            "/bin/sh",
            "-c",
            r#"
            /bin/sh -c '
                sleep 120 & echo first $!
                sleep 120 & echo second $!
            ' > "$1"
            read -r line && [ "$line" = done ] || exit 38
            exit 37
        "#,
            "agent",
        ])
        .arg(root.path().join("pids"))
        .stdin(Stdio::piped())
        .spawn()?;
    let mut tree = Tree { root, client };
    let parent = format!("PPid:\t{}", tree.client.id());
    assert!(
        wait_until(|| {
            let pids = tree.pids();
            pids.len() == 2
                && pids.iter().all(|(_, pid)| {
                    std::fs::read_to_string(format!("/proc/{pid}/status"))
                        .is_ok_and(|status| status.lines().any(|line| line == parent))
                })
        }),
        "both sleepers must be adopted before the first exit"
    );

    for role in ["first", "second"] {
        let pid = tree.pid(role);
        assert!(alive(pid), "a running adopted child was terminated");
        signal(pid, "TERM")?;
        // Unlike alive(), this must also reject an exited but unreaped PID.
        assert!(
            wait_until(|| matches!(std::fs::exists(format!("/proc/{pid}")), Ok(false))),
            "adopted {role} PID {pid} was not reaped during the Session"
        );
        assert!(tree.client.try_wait()?.is_none());
    }
    // Keep stdin open so the Agent's exit races the active SIGCHLD handler.
    tree.client
        .stdin
        .as_mut()
        .ok_or_else(|| io::Error::other("missing proxy stdin"))?
        .write_all(b"done\n")?;
    assert!(wait_until(|| tree
        .client
        .try_wait()
        .is_ok_and(|s| s.is_some())));
    assert_eq!(tree.client.wait()?.code(), Some(37));
    Ok(())
}

#[test]
fn client_eof_bounds_an_uncooperative_agent_lifetime() -> io::Result<()> {
    let root = TempRoot::new("tree-eof");
    std::fs::create_dir_all(root.path())?;
    let client = Command::new(proxy_binary())
        .arg("--log-root")
        .arg(root.path().join("logs"))
        .arg("--")
        .arg(fixture_binary())
        .env("ACP_PROXY_TREE_ROLE", "agent")
        .env("ACP_PROXY_TREE_PIDS", root.path().join("pids"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut tree = Tree { root, client };
    assert!(wait_until(|| tree.pids().len() == 3));
    drop(tree.client.stdin.take());
    let mut status = None;
    assert!(wait_until(|| {
        status = tree.client.try_wait().ok().flatten();
        status.is_some()
    }));
    assert_eq!(status.and_then(|value| value.code()), Some(137));
    tree.assert_descendants_gone();
    Ok(())
}
