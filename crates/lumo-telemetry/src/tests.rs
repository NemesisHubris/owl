use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::*;
use crate::consent::Answer;
use crate::worker::BATCH;

#[derive(Clone)]
struct Fake {
    /// What the account says; can change while the run goes.
    allowed: Arc<Mutex<Answer>>,
    /// Batches that went through.
    posts: Arc<Mutex<Vec<Value>>>,
    /// Make every send fail, like being offline.
    offline: Arc<AtomicBool>,
    /// Make the consent check never answer, like a server that doesn't reply.
    hung: Arc<AtomicBool>,
}

impl Sink for Fake {
    async fn allowed(&self) -> Answer {
        if self.hung.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        *self.allowed.lock().unwrap()
    }

    async fn post(&self, body: &Value) -> Result<(), String> {
        if self.offline.load(Ordering::SeqCst) {
            return Err("offline".into());
        }
        self.posts
            .lock()
            .map_err(|e| e.to_string())?
            .push(body.clone());
        Ok(())
    }
}

fn common() -> Common {
    Common::new(Surface::Headless, "source", "lumo")
}

fn started() -> Event {
    Event::SessionStarted(SessionStarted {
        resumed: false,
        forked: false,
        mode: "ask".into(),
        model: Some("lumo-garden".into()),
        harness: "lumo".into(),
        encrypted: true,
        privacy_guard: false,
        privacy_ml: false,
        first_run: false,
    })
}

fn start(allowed: bool, home: &std::path::Path) -> (Telemetry, Arc<Mutex<Vec<Value>>>) {
    let (t, posts, _) = start_offline(allowed, home, false);
    (t, posts)
}

fn start_offline(
    allowed: bool,
    home: &std::path::Path,
    offline: bool,
) -> (Telemetry, Arc<Mutex<Vec<Value>>>, Arc<AtomicBool>) {
    let answer = if allowed { Answer::Yes } else { Answer::No };
    let (t, posts, offline, _) = start_with(answer, home, offline);
    (t, posts, offline)
}

type Handles = (
    Telemetry,
    Arc<Mutex<Vec<Value>>>,
    Arc<AtomicBool>,
    Arc<Mutex<Answer>>,
);

fn start_with(answer: Answer, home: &std::path::Path, offline: bool) -> Handles {
    start_fake(answer, home, offline).0
}

fn start_fake(answer: Answer, home: &std::path::Path, offline: bool) -> (Handles, Arc<AtomicBool>) {
    let fake = Fake {
        allowed: Arc::new(Mutex::new(answer)),
        posts: Arc::default(),
        offline: Arc::new(AtomicBool::new(offline)),
        hung: Arc::default(),
    };
    let (posts, offline, allowed, hung) = (
        fake.posts.clone(),
        fake.offline.clone(),
        fake.allowed.clone(),
        fake.hung.clone(),
    );
    let t = Telemetry::spawn(
        fake,
        "macos-lumo@0.0.0".into(),
        Files::new(home, false),
        common(),
        None,
    );
    ((t, posts, offline, allowed), hung)
}

/// Events waiting in `home`'s outbox, from every run.
fn queued(home: &std::path::Path) -> usize {
    let Ok(dir) = std::fs::read_dir(home.join("telemetry-outbox")) else {
        return 0;
    };
    dir.flatten()
        .filter_map(|f| std::fs::read_to_string(f.path()).ok())
        .filter_map(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .map(|v| v.len())
        .sum()
}

/// A run that couldn't send its two events, ended: they wait in the outbox.
async fn leave_two_queued(home: &std::path::Path) {
    let (t, _, _) = start_offline(true, home, true);
    t.send(Event::DailyActive);
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    drop(t);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(queued(home), 2);
}

/// Every event sent, by name, across batches.
fn all_names(posts: &Arc<Mutex<Vec<Value>>>) -> Vec<String> {
    posts.lock().unwrap().iter().flat_map(names).collect()
}

fn names(body: &Value) -> Vec<String> {
    body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["eventType"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn sends_nothing_when_the_account_says_no() {
    let home = tempfile::tempdir().unwrap();
    let (t, posts) = start(false, home.path());
    t.send(Event::DailyActive);
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    assert!(posts.lock().unwrap().is_empty());
    assert!(
        !home.path().join("telemetry.json").exists(),
        "no install id is made without consent"
    );
    assert!(!home.path().join("telemetry-outbox").exists());
}

#[tokio::test]
async fn batches_until_finish_and_counts_a_day_once() {
    let home = tempfile::tempdir().unwrap();
    let (t, posts) = start(true, home.path());
    t.send(Event::DailyActive);
    t.send(started());
    t.send(Event::DailyActive);
    t.finish(Duration::from_secs(2)).await;

    let posts = posts.lock().unwrap();
    assert_eq!(posts.len(), 1, "one batch");
    assert_eq!(
        names(&posts[0]),
        ["lumo-code-daily-active", "lumo-code-session-started"]
    );
    let events = posts[0]["events"].as_array().unwrap();
    assert_eq!(events[0]["zId"], events[1]["zId"]);
    assert_ne!(events[0]["messageId"], events[1]["messageId"]);
    assert_eq!(events[1]["properties"]["data"]["surface"], "headless");
    assert_eq!(events[1]["properties"]["data"]["model"], "lumo-garden");
}

#[tokio::test]
async fn a_full_batch_goes_without_waiting_for_finish() {
    let home = tempfile::tempdir().unwrap();
    let (t, posts) = start(true, home.path());
    for _ in 0..BATCH {
        t.send(started());
    }
    for _ in 0..50 {
        if !posts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(posts.lock().unwrap().len(), 1);
    assert_eq!(
        posts.lock().unwrap()[0]["events"].as_array().unwrap().len(),
        BATCH
    );
}

#[tokio::test]
async fn off_is_a_no_op() {
    let t = Telemetry::off();
    assert!(!t.is_on());
    t.send(Event::DailyActive);
    t.finish(Duration::from_millis(10)).await;
}

#[tokio::test]
async fn a_failed_send_is_tried_again() {
    let home = tempfile::tempdir().unwrap();
    let (t, posts, offline) = start_offline(true, home.path(), true);
    t.send(Event::DailyActive);
    t.finish(Duration::from_secs(2)).await;
    assert!(posts.lock().unwrap().is_empty());

    offline.store(false, Ordering::SeqCst);
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    assert_eq!(
        all_names(&posts),
        ["lumo-code-daily-active", "lumo-code-session-started"]
    );
}

#[tokio::test]
async fn what_a_run_could_not_send_goes_with_the_next_run() {
    let home = tempfile::tempdir().unwrap();
    let (t, posts, _) = start_offline(true, home.path(), true);
    t.send(Event::DailyActive);
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    drop(t);
    // The worker ends once every handle is gone; give it a moment to let go of its file.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(posts.lock().unwrap().is_empty());

    // Same day: the day was counted already, and its event still goes, once.
    let (t, posts) = start(true, home.path());
    t.send(Event::DailyActive);
    t.finish(Duration::from_secs(2)).await;
    assert_eq!(
        all_names(&posts),
        ["lumo-code-daily-active", "lumo-code-session-started"]
    );
    drop(t);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let left = std::fs::read_dir(home.path().join("telemetry-outbox")).unwrap();
    assert_eq!(left.count(), 0, "nothing left to send");
}

#[tokio::test]
async fn the_account_saying_no_forgets_what_was_queued() {
    let home = tempfile::tempdir().unwrap();
    leave_two_queued(home.path()).await;
    let (t, posts) = start(false, home.path());
    t.finish(Duration::from_secs(2)).await;
    assert!(posts.lock().unwrap().is_empty());
    assert_eq!(queued(home.path()), 0);
}

// On Windows a file another handle has locked can't be read, which the `queued` helper does.
#[cfg(unix)]
#[tokio::test]
async fn not_knowing_keeps_every_event_until_the_account_says_yes() {
    let home = tempfile::tempdir().unwrap();
    leave_two_queued(home.path()).await;
    let (t, posts, _, allowed) = start_with(Answer::Unknown, home.path(), false);
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    assert!(posts.lock().unwrap().is_empty());
    assert_eq!(queued(home.path()), 3, "this run's event is kept too");

    *allowed.lock().unwrap() = Answer::Yes;
    t.finish(Duration::from_secs(2)).await;
    assert_eq!(all_names(&posts).len(), 3);
    assert_eq!(queued(home.path()), 0);
}

#[tokio::test]
async fn what_a_run_could_not_check_goes_with_the_next_run() {
    let home = tempfile::tempdir().unwrap();
    let (t, _, _, _) = start_with(Answer::Unknown, home.path(), false);
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    drop(t);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(queued(home.path()), 1);

    let (t, posts) = start(true, home.path());
    t.finish(Duration::from_secs(2)).await;
    assert_eq!(all_names(&posts), ["lumo-code-session-started"]);
}

// On Windows a file another handle has locked can't be read, which the `queued` helper does.
#[cfg(unix)]
#[tokio::test]
async fn a_no_after_not_knowing_forgets_everything() {
    let home = tempfile::tempdir().unwrap();
    leave_two_queued(home.path()).await;
    let (t, posts, _, allowed) = start_with(Answer::Unknown, home.path(), false);
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    assert_eq!(queued(home.path()), 3);
    assert!(
        home.path().join("telemetry.json").exists(),
        "the day was counted"
    );

    *allowed.lock().unwrap() = Answer::No;
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    assert!(posts.lock().unwrap().is_empty());
    assert_eq!(queued(home.path()), 0);
    assert!(
        !home.path().join("telemetry.json").exists(),
        "the install id is forgotten too"
    );
}

#[tokio::test]
async fn finish_keeps_to_its_limit_when_the_queue_is_full() {
    let home = tempfile::tempdir().unwrap();
    let ((t, ..), hung) = start_fake(Answer::Yes, home.path(), false);
    t.finish(Duration::from_secs(2)).await;
    // The worker gets a full batch and gets stuck checking consent…
    hung.store(true, Ordering::SeqCst);
    for _ in 0..BATCH {
        t.send(started());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    // …while the queue fills up behind it.
    for _ in 0..QUEUE * 2 {
        t.send(started());
    }
    let finished =
        tokio::time::timeout(Duration::from_secs(2), t.finish(Duration::from_millis(200))).await;
    assert!(finished.is_ok(), "finish waited past its limit");
}

#[tokio::test]
async fn a_local_opt_out_forgets_what_was_queued() {
    let home = tempfile::tempdir().unwrap();
    leave_two_queued(home.path()).await;
    std::fs::write(home.path().join("config.json"), r#"{"telemetry": false}"#).unwrap();
    // As `Telemetry::start` does, before any worker would run.
    let t = Telemetry::start(Options {
        home: home.path().to_path_buf(),
        account: None,
        common: common(),
    });
    assert!(!t.is_on());
    assert_eq!(queued(home.path()), 0);
    assert!(!home.path().join("telemetry.json").exists());
}

#[tokio::test]
async fn opting_out_during_a_run_stops_it_at_once() {
    let home = tempfile::tempdir().unwrap();
    let (t, posts, _, allowed) = start_with(Answer::Yes, home.path(), false);
    t.send(Event::DailyActive);
    t.finish(Duration::from_secs(2)).await;
    assert_eq!(posts.lock().unwrap().len(), 1);

    // Turned off in the account while the run goes: the next send doesn't happen.
    *allowed.lock().unwrap() = Answer::No;
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    *allowed.lock().unwrap() = Answer::Yes;
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    assert_eq!(posts.lock().unwrap().len(), 1, "nothing after the opt-out");
    assert_eq!(queued(home.path()), 0);
}

#[tokio::test]
async fn turning_it_off_in_the_config_stops_a_running_session() {
    let home = tempfile::tempdir().unwrap();
    let (t, posts) = start(true, home.path());
    t.send(Event::DailyActive);
    t.finish(Duration::from_secs(2)).await;
    std::fs::write(home.path().join("config.json"), r#"{"telemetry": false}"#).unwrap();
    t.send(started());
    t.finish(Duration::from_secs(2)).await;
    assert_eq!(all_names(&posts), ["lumo-code-daily-active"]);
    assert_eq!(queued(home.path()), 0);
}
