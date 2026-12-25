//! Two processes of the service on one database: one writer of the log at a time, and when one
//! is killed, even halfway through a write, the other carries on with the same log.

mod common;

use common::*;
use custody_core::bundle::{verify, Bundle, Options};
use custody_core::entry::{Entry, Event};
use custody_core::note::VerifierKey;
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BINARY: &str = env!("CARGO_BIN_EXE_custody-server");

struct Instance {
    process: Child,
    url: String,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Instance {
    /// SIGKILL: the process gets no chance to tidy up.
    fn kill(mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }
}

async fn start(database_url: &str, data: &Path) -> Instance {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let process = Command::new(BINARY)
        .args(["serve", "--listen", &format!("127.0.0.1:{port}")])
        .args(["--database-url", database_url, "--store"])
        .arg(data.join("store"))
        .arg("--data")
        .arg(data)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}");
    let instance = Instance { process, url };
    let started = Instant::now();
    while reqwest::get(format!("{}/health", instance.url))
        .await
        .is_err()
    {
        assert!(started.elapsed() < Duration::from_secs(30), "did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    instance
}

fn token_of(data: &Path, user: &str, role: &str) -> String {
    let out = Command::new(BINARY)
        .args(["dev-token", "--user", user, "--role", role, "--data"])
        .arg(data)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Lets `user` into case c1, which writes one line. True once the service has said it is done.
async fn grant(url: &str, token: &str, user: &str) -> bool {
    let sent = reqwest::Client::new()
        .put(format!("{url}/api/cases/c1/members/{user}"))
        .bearer_auth(token)
        .json(&json!({ "role": "viewer" }))
        .timeout(Duration::from_secs(20))
        .send()
        .await;
    sent.is_ok_and(|r| r.status().is_success())
}

/// Grants access one user after another until told to stop or the instance is gone.
fn writer(
    url: String,
    token: String,
    name: String,
    stop: Arc<AtomicBool>,
    count: Arc<AtomicUsize>,
) -> tokio::task::JoinHandle<Vec<String>> {
    tokio::spawn(async move {
        let mut done = Vec::new();
        for n in 0.. {
            let user = format!("{name}-{n}");
            if stop.load(Ordering::Relaxed) || !grant(&url, &token, &user).await {
                break;
            }
            done.push(user);
            count.fetch_add(1, Ordering::Relaxed);
        }
        done
    })
}

/// Waits for the writers to have made so many writes, however fast the machine is.
async fn until(count: &AtomicUsize, at_least: usize) {
    let started = Instant::now();
    while count.load(Ordering::Relaxed) < at_least {
        let made = count.load(Ordering::Relaxed);
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "only {made} of {at_least} writes"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn log_of(url: &str, token: &str) -> Bundle {
    reqwest::Client::new()
        .get(format!("{url}/api/log/bundle"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn granted(log: &Bundle) -> Vec<String> {
    log.entries
        .iter()
        .filter_map(|e| match Entry::decode(&e.data).unwrap().event {
            Event::AccessGranted { user, .. } => Some(user),
            _ => None,
        })
        .collect()
}

/// The whole log verifies, under the log's key and as an extension of an earlier checkpoint.
fn sound(log: &Bundle, key: &VerifierKey, earlier: &str) {
    let key = key.encode();
    let report = verify(
        log,
        &Default::default(),
        &Options {
            pinned_key: Some(&key),
            seen_checkpoint: Some(earlier),
            ..Default::default()
        },
    );
    assert!(report.ok(), "{:?}", report.findings);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres"]
async fn killing_one_of_two_instances_mid_write_leaves_one_unbroken_log() {
    let fresh = service().await;
    let database_url = fresh.database_url.clone();
    let sql = fresh.sql;
    drop((fresh.router, fresh.app));
    let data = std::env::temp_dir().join(format!("custody-two-{}", custody_server::new_id()));
    std::fs::create_dir_all(&data).unwrap();

    // The second starts after the first has made the keys.
    let a = start(&database_url, &data).await;
    let b = start(&database_url, &data).await;
    let sam = token_of(&data, "sam", "supervisor");
    let audrey = token_of(&data, "audrey", "auditor");
    let key = VerifierKey::parse(&std::fs::read_to_string(data.join("log.pub")).unwrap()).unwrap();
    let made = reqwest::Client::new()
        .post(format!("{}/api/cases", a.url))
        .bearer_auth(&sam)
        .json(&json!({ "id": "c1", "kind": "traffic", "title": "stop" }))
        .send()
        .await
        .unwrap();
    assert!(made.status().is_success());
    // Each instance sees what the other wrote, in one sequence.
    assert!(grant(&a.url, &sam, "first").await);
    assert!(grant(&b.url, &sam, "second").await);
    let earlier = log_of(&b.url, &audrey).await.checkpoint;

    // A database statement that is slow for one user holds the first instance inside its
    // transaction, its line written and not committed.
    sql.batch_execute(
        "CREATE FUNCTION dawdle() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN IF NEW.data LIKE '%halfway%' THEN PERFORM pg_sleep(4); END IF; RETURN NEW; END $$; \
         CREATE TRIGGER dawdle AFTER INSERT ON log FOR EACH ROW EXECUTE FUNCTION dawdle();",
    )
    .await
    .unwrap();
    let (url, token) = (a.url.clone(), sam.clone());
    let halfway = tokio::spawn(async move { grant(&url, &token, "halfway").await });
    let started = Instant::now();
    loop {
        let asleep: i64 = sql
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'PgSleep'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if asleep == 1 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the write never began"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    a.kill();
    assert!(
        !halfway.await.unwrap(),
        "the killed instance never answered"
    );
    assert!(
        grant(&b.url, &sam, "after").await,
        "the other instance carries on"
    );
    let log = log_of(&b.url, &audrey).await;
    sound(&log, &key, &earlier);
    let users = granted(&log);
    assert!(
        users.ends_with(&["second".into(), "after".into()]),
        "{users:?}"
    );
    assert!(!users.contains(&"halfway".into()), "{users:?}");
    let member: i64 = sql
        .query_one(
            "SELECT count(*) FROM members WHERE user_id = 'halfway'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(member, 0, "the change went with its line, or not at all");
    sql.batch_execute("DROP TRIGGER dawdle ON log; DROP FUNCTION dawdle();")
        .await
        .unwrap();

    // Now under load: both write at once, one is killed somewhere in the middle of it.
    let mut done = vec!["first".into(), "second".into(), "after".into()];
    let mut checkpoint = log.checkpoint.clone();
    let mut survivor = b;
    for round in 0..4 {
        let victim = start(&database_url, &data).await;
        let stop = Arc::new(AtomicBool::new(false));
        let count = Arc::new(AtomicUsize::new(0));
        let writers: Vec<_> = (0..6)
            .map(|n| {
                let url = if n % 2 == 0 {
                    &victim.url
                } else {
                    &survivor.url
                };
                writer(
                    url.clone(),
                    sam.clone(),
                    format!("r{round}w{n}"),
                    stop.clone(),
                    count.clone(),
                )
            })
            .collect();
        // Killed while all six write, at another point each round; then the survivor goes on.
        until(&count, 8 + 5 * round).await;
        victim.kill();
        until(&count, count.load(Ordering::Relaxed) + 10).await;
        stop.store(true, Ordering::Relaxed);
        for w in writers {
            done.extend(w.await.unwrap());
        }
        let log = log_of(&survivor.url, &audrey).await;
        sound(&log, &key, &checkpoint);
        checkpoint = log.checkpoint.clone();
        let users = granted(&log);
        for user in &done {
            let lines = users.iter().filter(|u| *u == user).count();
            assert_eq!(
                lines, 1,
                "round {round}: {user} is in the log {lines} times"
            );
        }
        // Swap: the next round kills an instance that has been writing all along.
        if round == 1 {
            let next = start(&database_url, &data).await;
            survivor.kill();
            survivor = next;
        }
    }

    // A fresh instance reads the whole log back and accepts it.
    let c = start(&database_url, &data).await;
    sound(&log_of(&c.url, &audrey).await, &key, &checkpoint);
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn only_the_jobs_of_a_dead_instance_are_failed() {
    let s = service().await;
    s.case("c1").await;
    let id = s.upload("c1", &footage(100)).await;
    for (job, kind, owner) in [
        ("live", "detect", s.app.instance.as_str()),
        ("lost", "render", "gone"),
    ] {
        s.sql
            .execute(
                "INSERT INTO jobs (id, item_id, kind, actor, status, created_at, instance) VALUES ($1, $2, $3, 'olga', 'running', '', $4)",
                &[&job, &id, &kind, &owner],
            )
            .await
            .unwrap();
    }
    // A second instance starting beside the first fails nothing the first is doing.
    let _second =
        custody_server::App::new(config(&s.database_url, s.store.clone(), s.anchor.clone()))
            .await
            .unwrap();
    let jobs: Value = s
        .call("GET", &format!("/api/items/{id}/jobs"), "olga", None)
        .await
        .json();
    let state = |job: &str| {
        jobs.as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == job)
            .map(|j| j["status"].clone())
    };
    assert_eq!(state("live"), Some(json!("running")));
    assert_eq!(state("lost"), Some(json!("failed")));
}
