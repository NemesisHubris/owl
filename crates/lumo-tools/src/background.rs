//! Owl: commands that run in the background. `bash__run` with `run_in_background` starts one and
//! returns at once; a command that is already running can be moved there (ctrl+b). The agent
//! keeps working, reads a task's output with `bash__task_output` and stops it with
//! `bash__task_stop`. A task belongs to the session that started it; Esc does not stop it, and
//! quitting Owl does.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::{Effect, Tool, ToolContext, ToolOutput, ToolSpec};

/// Output kept per task; older output is dropped from the start.
const KEEP: usize = 1024 * 1024;
/// Most tasks running at once, for all sessions.
const MAX_RUNNING: usize = 8;
/// Most characters one `bash__task_output` call returns.
const READ_LIMIT: usize = 30_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Running,
    Exited(Option<i32>),
    Stopped,
}

pub struct Buf {
    data: Vec<u8>,
    /// Bytes dropped from the start, so offsets stay the same as it fills.
    dropped: usize,
    cap: usize,
}

impl Default for Buf {
    fn default() -> Self {
        Self::new(KEEP)
    }
}

impl Buf {
    pub fn new(cap: usize) -> Self {
        Self {
            data: Vec::new(),
            dropped: 0,
            cap,
        }
    }

    /// Everything kept, as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.data).into_owned()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        if self.data.len() > self.cap {
            let cut = self.data.len() - self.cap;
            self.data.drain(..cut);
            self.dropped += cut;
        }
    }

    fn end(&self) -> usize {
        self.dropped + self.data.len()
    }

    /// The text from absolute offset `from` on (or from the start of what is kept).
    fn from(&self, from: usize) -> (String, bool) {
        let skipped = from < self.dropped;
        let at = from.saturating_sub(self.dropped).min(self.data.len());
        (
            String::from_utf8_lossy(&self.data[at..]).into_owned(),
            skipped,
        )
    }
}

pub struct Task {
    pub id: u32,
    pub command: String,
    pub session: Option<String>,
    pub started: Instant,
    pid: Option<u32>,
    /// A job that is not a process (a subagent) is stopped through this.
    cancel: Option<tokio_util::sync::CancellationToken>,
    state: Mutex<State>,
    ended: Mutex<Option<Instant>>,
    out: Arc<Mutex<Buf>>,
    /// Where the model's last read stopped.
    read_to: Mutex<usize>,
    told_model: Mutex<bool>,
    told_user: Mutex<bool>,
}

impl Task {
    pub fn state(&self) -> State {
        *self.state.lock().unwrap()
    }

    pub fn running(&self) -> bool {
        self.state() == State::Running
    }

    /// How long it has run, or ran.
    pub fn age(&self) -> Duration {
        let end = (*self.ended.lock().unwrap()).unwrap_or_else(Instant::now);
        end.saturating_duration_since(self.started)
    }

    pub fn status(&self) -> String {
        match self.state() {
            State::Running => "running".into(),
            State::Exited(Some(c)) => format!("exited with code {c}"),
            State::Exited(None) => "killed by a signal".into(),
            State::Stopped => "stopped".into(),
        }
    }

    /// The last `n` characters of its output.
    pub fn tail(&self, n: usize) -> String {
        let (text, _) = self.out.lock().unwrap().from(0);
        let skip = text.chars().count().saturating_sub(n);
        text.chars().skip(skip).collect()
    }
}

fn tasks() -> &'static Mutex<Vec<Arc<Task>>> {
    static T: OnceLock<Mutex<Vec<Arc<Task>>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(Vec::new()))
}

/// The tasks of `session` (all of them for `None`), oldest first.
pub fn list(session: Option<&str>) -> Vec<Arc<Task>> {
    tasks()
        .lock()
        .unwrap()
        .iter()
        .filter(|t| session.is_none() || t.session.as_deref() == session)
        .cloned()
        .collect()
}

pub fn get(session: Option<&str>, id: u32) -> Option<Arc<Task>> {
    list(session).into_iter().find(|t| t.id == id)
}

pub fn running(session: Option<&str>) -> usize {
    list(session).iter().filter(|t| t.running()).count()
}

/// Whether `session` has a task that is running, or ended without the user being told.
pub fn unreported(session: &str) -> bool {
    list(Some(session))
        .iter()
        .any(|t| t.running() || !*t.told_user.lock().unwrap())
}

/// Tasks that ended and haven't been reported to the model yet, marked as reported.
pub fn news_for_model(session: &str) -> Vec<String> {
    list(Some(session))
        .into_iter()
        .filter(|t| !t.running())
        .filter(|t| !std::mem::replace(&mut *t.told_model.lock().unwrap(), true))
        .map(|t| {
            format!(
                "Background task {} (`{}`) {} after {}. Read what it printed with bash__task_output id={}.",
                t.id,
                crate::clip_command(&t.command),
                t.status(),
                crate::human_duration(t.age().as_secs_f64()),
                t.id
            )
        })
        .collect()
}

/// Tasks that ended and the user hasn't been told about, marked as told.
pub fn news_for_user(session: &str) -> Vec<String> {
    list(Some(session))
        .into_iter()
        .filter(|t| !t.running())
        .filter(|t| !std::mem::replace(&mut *t.told_user.lock().unwrap(), true))
        .map(|t| {
            format!(
                "background task {} {} · {}",
                t.id,
                t.status(),
                crate::clip_command(&t.command)
            )
        })
        .collect()
}

/// Stop task `id`: its whole process group is killed.
pub fn stop(session: Option<&str>, id: u32) -> Result<String, String> {
    let task = get(session, id).ok_or_else(|| format!("no background task {id}"))?;
    if !task.running() {
        return Ok(format!(
            "task {id} had already finished ({})",
            task.status()
        ));
    }
    *task.state.lock().unwrap() = State::Stopped;
    *task.ended.lock().unwrap() = Some(Instant::now());
    crate::bash::kill_group(task.pid);
    if let Some(c) = &task.cancel {
        c.cancel();
    }
    Ok(format!("stopped task {id}"))
}

/// Stop every task (quitting Owl).
pub fn stop_all() {
    for t in list(None) {
        if t.running() {
            *t.state.lock().unwrap() = State::Stopped;
            crate::bash::kill_group(t.pid);
            if let Some(c) = &t.cancel {
                c.cancel();
            }
        }
    }
}

// ---------------------------------------------------------------------------- moving to it

struct Handoff {
    notify: tokio::sync::Notify,
    /// The session whose running command should move, set before the wake-up.
    want: Mutex<Option<String>>,
}

fn handoff() -> &'static Handoff {
    static H: OnceLock<Handoff> = OnceLock::new();
    H.get_or_init(|| Handoff {
        notify: tokio::sync::Notify::new(),
        want: Mutex::new(None),
    })
}

/// Ask the command `session` is running in the foreground to move to the background (ctrl+b).
pub fn request_handoff(session: &str) {
    let h = handoff();
    *h.want.lock().unwrap() = Some(session.to_string());
    h.notify.notify_waiters();
}

/// Resolves when `session` asks for its running command to move to the background.
pub async fn handed_off(session: Option<&str>) {
    let h = handoff();
    loop {
        let wait = h.notify.notified();
        tokio::pin!(wait);
        wait.as_mut().enable();
        wait.await;
        let want = h.want.lock().unwrap().clone();
        if want.as_deref() == session || session.is_none() {
            return;
        }
    }
}

/// Copy what `r` gives into `own` and `all` until it ends.
pub(crate) async fn pump<R: AsyncRead + Unpin>(
    mut r: R,
    own: Arc<Mutex<Buf>>,
    all: Arc<Mutex<Buf>>,
) {
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                own.lock().unwrap().push(&buf[..n]);
                all.lock().unwrap().push(&buf[..n]);
            }
        }
    }
}

fn register(
    command: &str,
    session: Option<String>,
    pid: Option<u32>,
    cancel: Option<tokio_util::sync::CancellationToken>,
    out: Arc<Mutex<Buf>>,
    started: Instant,
) -> Result<Arc<Task>, String> {
    if running(None) >= MAX_RUNNING {
        return Err(format!(
            "{MAX_RUNNING} background tasks are already running; stop one first"
        ));
    }
    static NEXT: OnceLock<Mutex<u32>> = OnceLock::new();
    let id = {
        let mut n = NEXT.get_or_init(|| Mutex::new(0)).lock().unwrap();
        *n += 1;
        *n
    };
    let task = Arc::new(Task {
        id,
        command: command.to_string(),
        session,
        started,
        pid,
        cancel,
        state: Mutex::new(State::Running),
        ended: Mutex::new(None),
        out,
        read_to: Mutex::new(0),
        told_model: Mutex::new(false),
        told_user: Mutex::new(false),
    });
    tasks().lock().unwrap().push(task.clone());
    Ok(task)
}

/// Run `job` as a background task that is not a process (a subagent): `job` is given a token
/// that `bash__task_stop` cancels, and the text it returns is the task's output. It keeps going
/// when the turn that started it is interrupted. Owl addition.
pub fn spawn_job<F>(
    label: &str,
    session: Option<String>,
    job: impl FnOnce(tokio_util::sync::CancellationToken) -> F,
) -> Result<Arc<Task>, String>
where
    F: std::future::Future<Output = String> + Send + 'static,
{
    let cancel = tokio_util::sync::CancellationToken::new();
    let out = Arc::new(Mutex::new(Buf::default()));
    let task = register(
        label,
        session,
        None,
        Some(cancel.clone()),
        out.clone(),
        Instant::now(),
    )?;
    let fut = job(cancel);
    let watcher = task.clone();
    tokio::spawn(async move {
        let text = fut.await;
        out.lock().unwrap().push(text.as_bytes());
        let mut state = watcher.state.lock().unwrap();
        if *state == State::Running {
            *state = State::Exited(Some(0));
            *watcher.ended.lock().unwrap() = Some(Instant::now());
        }
    });
    Ok(task)
}

/// Take over a running command as a background task: `child` is waited for from now on, and its
/// output (already in `out`, still being added to) is the task's.
pub fn adopt(
    command: &str,
    session: Option<String>,
    mut child: tokio::process::Child,
    out: Arc<Mutex<Buf>>,
    started: Instant,
) -> Result<Arc<Task>, String> {
    let task = register(command, session, child.id(), None, out, started)?;
    let watcher = task.clone();
    tokio::spawn(async move {
        let status = child.wait().await;
        let mut state = watcher.state.lock().unwrap();
        // A task that was stopped stays stopped.
        if *state == State::Running {
            *state = State::Exited(status.ok().and_then(|s| s.code()));
            *watcher.ended.lock().unwrap() = Some(Instant::now());
        }
    });
    Ok(task)
}

// ---------------------------------------------------------------------------------- tools

pub struct TaskOutput;

impl Tool for TaskOutput {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "bash__task_output".into(),
            description: "Read a background command's output (started with bash__run and \
                run_in_background, or moved there by the user): what it printed since you last \
                read it, and whether it is still running. Without `id`, lists the background \
                tasks. `all` reads from the start. Returns at most 30k characters."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "The task id (omit to list the tasks)" },
                    "all": { "type": "boolean", "description": "Read from the start, not from the last read" }
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn title(&self, args: &Value) -> String {
        match args.get("id").and_then(Value::as_u64) {
            Some(id) => format!("task {id}"),
            None => "background tasks".into(),
        }
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move {
            let session = ctx.session.as_deref();
            let Some(id) = args.get("id").and_then(Value::as_u64) else {
                let all = list(session);
                if all.is_empty() {
                    return ToolOutput::ok("No background tasks.", "none");
                }
                let lines: Vec<String> = all
                    .iter()
                    .map(|t| {
                        format!(
                            "{}: {} ({}) {}",
                            t.id,
                            t.status(),
                            crate::human_duration(t.age().as_secs_f64()),
                            crate::clip_command(&t.command)
                        )
                    })
                    .collect();
                return ToolOutput::ok(lines.join("\n"), format!("{} tasks", all.len()));
            };
            let Some(task) = get(session, id as u32) else {
                return ToolOutput::error(format!("no background task {id}"));
            };
            let from = if args.get("all").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                *task.read_to.lock().unwrap()
            };
            let (text, skipped, end) = {
                let b = task.out.lock().unwrap();
                let (t, s) = b.from(from);
                (t, s, b.end())
            };
            *task.read_to.lock().unwrap() = end;
            let (shown, cut) = crate::tail(&text, READ_LIMIT);
            let mut content = format!("Task {id} is {}.\n", task.status());
            if skipped {
                content.push_str("[Older output was dropped.]\n");
            }
            if cut {
                content.push_str("[... earlier output cut ...]\n");
            }
            if shown.is_empty() {
                content.push_str("(no new output)\n");
            } else {
                content.push_str(&shown);
            }
            ToolOutput::ok(content, task.status())
        }
        .boxed()
    }
}

pub struct TaskStop;

impl Tool for TaskStop {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "bash__task_stop".into(),
            description: "Stop a background command by its task id.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "id": { "type": "integer", "description": "The task id" } },
                "required": ["id"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Execute
    }

    fn title(&self, args: &Value) -> String {
        format!(
            "stop task {}",
            args.get("id").and_then(Value::as_u64).unwrap_or(0)
        )
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move {
            let Some(id) = args.get("id").and_then(Value::as_u64) else {
                return ToolOutput::error("missing integer argument `id`");
            };
            match stop(ctx.session.as_deref(), id as u32) {
                Ok(msg) => ToolOutput::ok(msg.clone(), msg),
                Err(e) => ToolOutput::error(e),
            }
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_job_runs_on_its_own_and_can_be_stopped() {
        let done = spawn_job("quick job", Some("job-test".into()), |_| async {
            "the answer".to_string()
        })
        .unwrap();
        for _ in 0..50 {
            if !done.running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(done.status(), "exited with code 0");
        assert_eq!(done.tail(100), "the answer");
        assert_eq!(news_for_model("job-test").len(), 1);
        assert!(news_for_model("job-test").is_empty(), "told once");

        let slow = spawn_job("slow job", Some("job-test-2".into()), |cancel| async move {
            cancel.cancelled().await;
            "cut short".to_string()
        })
        .unwrap();
        assert!(slow.running());
        assert_eq!(
            stop(Some("job-test-2"), slow.id).unwrap(),
            format!("stopped task {}", slow.id)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(slow.status(), "stopped", "a stopped job stays stopped");
    }

    #[test]
    fn the_buffer_keeps_the_end_and_counts_what_it_dropped() {
        let mut b = Buf::default();
        b.push(b"hello ");
        b.push(b"world");
        assert_eq!(b.from(0), ("hello world".into(), false));
        assert_eq!(b.from(6), ("world".into(), false));
        b.push(&vec![b'x'; KEEP]);
        assert_eq!(b.end(), 11 + KEEP);
        let (_, skipped) = b.from(0);
        assert!(skipped);
        assert_eq!(b.from(b.end()).0, "");
    }

    #[tokio::test]
    async fn a_command_moves_to_the_background_and_is_read_and_stopped() {
        let sh = || {
            let mut c = tokio::process::Command::new("sh");
            c.args(["-c", "echo started; sleep 30"])
                .stdout(std::process::Stdio::piped())
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            crate::bash::detach(&mut c);
            c
        };
        let mut child = sh().spawn().unwrap();
        let out = Arc::new(Mutex::new(Buf::default()));
        let pumped = tokio::spawn(pump(
            child.stdout.take().unwrap(),
            Arc::new(Mutex::new(Buf::default())),
            out.clone(),
        ));
        let task = adopt(
            "echo started; sleep 30",
            Some("s-test".into()),
            child,
            out,
            Instant::now(),
        )
        .unwrap();
        for _ in 0..100 {
            if task.tail(100).contains("started") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(task.running());
        assert_eq!(task.tail(100).trim(), "started");
        assert_eq!(list(Some("s-test")).len(), 1);
        assert!(list(Some("other")).is_empty());
        assert!(news_for_model("s-test").is_empty(), "still running");
        assert_eq!(
            stop(Some("other"), task.id).unwrap_err(),
            format!("no background task {}", task.id)
        );
        stop(Some("s-test"), task.id).unwrap();
        assert_eq!(task.state(), State::Stopped);
        pumped.await.unwrap();
        let news = news_for_model("s-test");
        assert_eq!(news.len(), 1, "{news:?}");
        assert!(news[0].contains("stopped") && news[0].contains("bash__task_output"));
        assert!(news_for_model("s-test").is_empty(), "told once");
        assert_eq!(news_for_user("s-test").len(), 1);
    }
}
