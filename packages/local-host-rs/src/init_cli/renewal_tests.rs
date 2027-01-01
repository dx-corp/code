//! Several engines on one computer share one saved login.
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

const HOUR_MS: i64 = 3_600_000;

/// A sign-in server with Identity's rule: a refresh token works once. Sent again
/// within the grace period it gets a second successor, as long as nobody has
/// used a later one. Any other repeat ends the session.
struct SignIn {
    /// When each token was used, by number.
    used: Vec<Option<Instant>>,
    grace: Duration,
    /// Answers nobody until this many requests have arrived.
    together: u32,
    /// Turns away the second request, once the first engine has saved its login here.
    refuse_second_after: Option<PathBuf>,
    requests: u32,
    ended: bool,
}

impl SignIn {
    fn renew(&mut self, sent: usize) -> Option<usize> {
        let in_grace = match self.used.get(sent) {
            None => false,
            Some(None) => true,
            Some(Some(used)) => {
                used.elapsed() < self.grace && self.used[sent + 1..].iter().all(Option::is_none)
            }
        };
        if self.ended || !in_grace {
            self.ended = true;
            return None;
        }
        self.used[sent].get_or_insert_with(Instant::now);
        self.used.push(None);
        Some(self.used.len() - 1)
    }
}

async fn answer(mut stream: TcpStream, state: Arc<StdMutex<SignIn>>) {
    let mut request = Vec::new();
    let mut chunk = [0_u8; 4096];
    while !request.ends_with(b"}") {
        match stream.read(&mut chunk).await {
            Ok(size) if size > 0 => request.extend_from_slice(&chunk[..size]),
            _ => return,
        }
    }
    let request = String::from_utf8_lossy(&request).into_owned();
    let sent = request
        .rsplit_once("refresh-")
        .and_then(|(_, rest)| rest.trim_end_matches(['"', '}']).parse().ok())
        .expect("a numbered refresh token");
    let (number, together, refuse_after) = {
        let mut state = state.lock().expect("sign-in state");
        state.requests += 1;
        let refuse_after = state.refuse_second_after.clone();
        (state.requests, state.together, refuse_after)
    };
    wait_until(|| state.lock().expect("sign-in state").requests >= together).await;
    let refused = match refuse_after {
        Some(home) if number == 2 => {
            wait_until(
                || matches!(read_login_file(&home), Ok(Some(login)) if login.access == "access-1"),
            )
            .await;
            true
        }
        _ => false,
    };
    let renewed = if refused {
        None
    } else {
        state.lock().expect("sign-in state").renew(sent)
    };
    let (status, body) = match renewed {
        Some(next) => (
            200,
            json!({
                "access_token": format!("access-{next}"),
                "refresh_token": format!("refresh-{next}"),
                "expires_in": 3_600
            }),
        ),
        None => (401, json!({"error": "refused"})),
    };
    let _ = write_http(&mut stream, status, &body.to_string()).await;
}

async fn wait_until(done: impl Fn() -> bool) {
    while !done() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn serve_sign_in(
    grace: Duration,
    together: u32,
    refuse_second_after: Option<&Path>,
) -> (String, Arc<StdMutex<SignIn>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    let state = Arc::new(StdMutex::new(SignIn {
        used: vec![None],
        grace,
        together,
        refuse_second_after: refuse_second_after.map(Path::to_path_buf),
        requests: 0,
        ended: false,
    }));
    let shared = state.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, shared.clone()));
        }
    });
    (address, state)
}

/// A login that is good for an hour, so that no test depends on its own speed.
fn saved_login(identity: &str, number: u32) -> OAuthCredentials {
    let mut metadata = Map::new();
    metadata.insert(
        "identityBaseUrl".to_owned(),
        Value::String(identity.to_owned()),
    );
    OAuthCredentials {
        credential_type: "oauth".to_owned(),
        refresh: format!("refresh-{number}"),
        access: format!("access-{number}"),
        expires: Utc::now().timestamp_millis() + HOUR_MS,
        metadata,
    }
}

fn write_login(home: &Path, login: &OAuthCredentials) {
    atomic_private_write(
        &home.join("oauth.json"),
        &serde_json::to_vec(&json!({ "evalops": login })).expect("encode login"),
    )
    .expect("save login");
}

/// Makes the saved login one that has run out.
fn expire_saved(home: &Path) {
    let mut login = read_login_file(home)
        .expect("read login")
        .expect("saved login");
    login.expires = 0;
    write_login(home, &login);
}

/// Stands in for the keychain of a test process. Without one it cannot be read,
/// as unit tests never open the real one.
static KEYCHAIN: StdMutex<Option<(KeychainAnswer, u32)>> = StdMutex::new(None);

#[derive(Clone)]
enum KeychainAnswer {
    Login(String),
    Locked,
}

pub(super) fn read_keychain() -> KeychainRead {
    match KEYCHAIN.lock().expect("test keychain").as_mut() {
        Some((answer, reads)) => {
            *reads += 1;
            match answer {
                KeychainAnswer::Login(raw) => KeychainRead::Login(raw.clone()),
                KeychainAnswer::Locked => KeychainRead::Failed(anyhow!("locked")),
            }
        }
        None => KeychainRead::Failed(anyhow!("no keychain in unit tests")),
    }
}

/// One engine process. It answers every line it is sent:
/// - `access`: the access token it would use, or the reason it has none
/// - `expire`: the login it remembers has run out
/// - `locked` and `login …`: what its keychain says from now on
/// - `rested`: the wait after a failed keychain read is over
/// - `reads`: how often its keychain was asked
struct Engine {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Engine {
    fn start(home: &Path) -> Self {
        Self::spawn(home, "file")
    }

    fn with_keychain(home: &Path, login: &OAuthCredentials) -> Self {
        let mut engine = Self::spawn(home, "auto");
        engine.keep(login);
        engine
    }

    fn keep(&mut self, login: &OAuthCredentials) {
        let login = serde_json::to_string(login).expect("encode login");
        self.tell(&format!("login {login}"));
    }

    fn spawn(home: &Path, storage: &str) -> Self {
        let mut child = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--ignored", "--exact", "--nocapture", "--test-threads=1"])
            .arg("init_cli::renewal_tests::engine_process")
            .env("MAESTRO_HOME", home)
            .env("MAESTRO_OAUTH_STORAGE_MODE", storage)
            .env_remove("MAESTRO_DISABLE_KEYCHAIN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start engine");
        let input = child.stdin.take().expect("engine input");
        let output = BufReader::new(child.stdout.take().expect("engine output"));
        Self {
            child,
            input,
            output,
        }
    }

    fn access(&mut self) -> String {
        self.tell("access")
    }

    fn tell(&mut self, instruction: &str) -> String {
        self.ask(instruction);
        self.answer()
    }

    fn ask(&mut self, instruction: &str) {
        writeln!(self.input, "{instruction}").expect("ask engine");
    }

    fn answer(&mut self) -> String {
        loop {
            let mut line = String::new();
            let size = self.output.read_line(&mut line).expect("engine answer");
            assert!(size > 0, "the engine stopped");
            if let Some((_, answer)) = line.split_once("ENGINE ") {
                return answer.trim().to_owned();
            }
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "started as a process of its own by the tests below"]
fn engine_process() {
    let keychain = |answer| *KEYCHAIN.lock().expect("test keychain") = Some((answer, 0));
    for line in std::io::stdin().lines() {
        let line = line.expect("instruction");
        let (word, rest) = line.split_once(' ').unwrap_or((&line, ""));
        let answer = match word {
            "access" => match load_current_evalops_snapshot() {
                Ok(Some(login)) => login.access,
                Ok(None) => "signed out".to_owned(),
                Err(error) => format!("failed: {error:#}"),
            },
            "expire" => {
                let mut cache = lock_credential_cache();
                cache
                    .credentials
                    .as_mut()
                    .expect("a remembered login")
                    .expires = 0;
                "done".to_owned()
            }
            "locked" => {
                keychain(KeychainAnswer::Locked);
                "done".to_owned()
            }
            "login" => {
                keychain(KeychainAnswer::Login(rest.to_owned()));
                "done".to_owned()
            }
            "rested" => {
                let waiting = lock_credential_cache().keychain_rest.take();
                waiting.map_or("was not waiting", |_| "done").to_owned()
            }
            "reads" => {
                let keychain = KEYCHAIN.lock().expect("test keychain");
                keychain.as_ref().map_or(0, |(_, reads)| *reads).to_string()
            }
            other => panic!("unknown instruction {other}"),
        };
        println!("ENGINE {answer}");
    }
}

/// Two engines that have both read the first login, which has then run out.
fn two_engines(identity: &str, home: &Path) -> [Engine; 2] {
    write_login(home, &saved_login(identity, 0));
    let mut engines = [Engine::start(home), Engine::start(home)];
    for engine in &mut engines {
        assert_eq!(engine.access(), "access-0");
    }
    expire(&mut engines, home);
    engines
}

fn expire(engines: &mut [Engine], home: &Path) {
    expire_saved(home);
    for engine in engines {
        engine.tell("expire");
    }
}

fn renew_together(engines: &mut [Engine; 2]) -> [String; 2] {
    for engine in &mut *engines {
        engine.ask("access");
    }
    let mut answers = [engines[0].answer(), engines[1].answer()];
    answers.sort();
    answers
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_engines_share_each_renewal() {
    let home = tempfile::tempdir().expect("home");
    let (identity, server) = serve_sign_in(Duration::ZERO, 1, None).await;
    let mut engines = two_engines(&identity, home.path());
    for round in 1..=3_u32 {
        // The engines take turns to be the one that renews.
        engines.reverse();
        let renewed = format!("access-{round}");
        for engine in &mut engines {
            assert_eq!(engine.access(), renewed);
        }
        expire(&mut engines, home.path());
    }
    let server = server.lock().expect("sign-in state");
    assert_eq!((server.requests, server.ended), (3, false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_engines_renewing_at_the_same_moment_both_stay_signed_in() {
    let home = tempfile::tempdir().expect("home");
    let (identity, server) = serve_sign_in(Duration::from_mins(10), 2, None).await;
    let mut engines = two_engines(&identity, home.path());
    assert_eq!(renew_together(&mut engines), ["access-1", "access-2"]);
    // Only one of the two was saved. From here on both engines use that one.
    expire(&mut engines, home.path());
    for engine in &mut engines {
        assert_eq!(engine.access(), "access-3");
    }
    let server = server.lock().expect("sign-in state");
    assert_eq!((server.requests, server.ended), (3, false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_whose_renewal_fails_uses_the_one_another_engine_saved() {
    let home = tempfile::tempdir().expect("home");
    let (identity, server) = serve_sign_in(Duration::from_mins(10), 2, Some(home.path())).await;
    let mut engines = two_engines(&identity, home.path());
    assert_eq!(renew_together(&mut engines), ["access-1", "access-1"]);
    assert_eq!(server.lock().expect("sign-in state").requests, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_keychain_is_asked_again_later_and_no_old_login_is_sent() {
    let home = tempfile::tempdir().expect("home");
    let (identity, server) = serve_sign_in(Duration::ZERO, 1, None).await;
    let old = saved_login(&identity, 0);
    let mut engine = Engine::with_keychain(home.path(), &old);
    // An older login was left in the file when the keychain took over.
    write_login(home.path(), &old);
    expire_saved(home.path());
    std::fs::write(keychain_sentinel(home.path()), "{}").expect("sentinel");
    assert_eq!(engine.access(), "access-0");

    engine.tell("expire");
    engine.tell("locked");
    for failed_reads in 1..=3_u32 {
        for _ in 0..5 {
            assert_eq!(engine.access(), "signed out");
        }
        assert_eq!(engine.tell("reads"), failed_reads.to_string());
        assert_eq!(engine.tell("rested"), "done");
    }
    assert_eq!(server.lock().expect("sign-in state").requests, 0);

    // Another engine renewed meanwhile. This one picks that up without a restart.
    engine.keep(&saved_login(&identity, 7));
    assert_eq!(engine.access(), "access-7");
    assert_eq!(server.lock().expect("sign-in state").requests, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renewal_the_keychain_did_not_take_is_the_one_used_next() {
    let home = tempfile::tempdir().expect("home");
    let (identity, server) = serve_sign_in(Duration::ZERO, 1, None).await;
    let mut old = saved_login(&identity, 0);
    old.expires = 0;
    std::fs::write(keychain_sentinel(home.path()), "{}").expect("sentinel");
    // Test processes cannot write a keychain, so the renewal goes to the file.
    let mut first = Engine::with_keychain(home.path(), &old);
    assert_eq!(first.access(), "access-1");
    assert!(!keychain_sentinel(home.path()).exists());
    // The keychain still answers with the login that was just replaced.
    let mut second = Engine::with_keychain(home.path(), &old);
    assert_eq!(second.access(), "access-1");
    // And when it is locked, the file is the latest.
    second.tell("expire");
    second.tell("locked");
    assert_eq!(second.access(), "access-1");
    let server = server.lock().expect("sign-in state");
    assert_eq!((server.requests, server.ended), (1, false));
}

#[test]
fn a_keychain_that_failed_rests_for_the_whole_wait_and_no_login_is_remembered() {
    let home = tempfile::tempdir().expect("home");
    let context = CredentialStorageContext {
        home: home.path().to_path_buf(),
        force_file: false,
        force_keychain: false,
    };
    let reads = std::cell::Cell::new(0);
    let start = Instant::now();
    let read = |cache: &mut CredentialCache, seconds: u64, answer: fn() -> KeychainRead| {
        let now = start + Duration::from_secs(seconds);
        let login = cache.read_saved(context.clone(), now, || {
            reads.set(reads.get() + 1);
            answer()
        });
        login.expect("read").is_some()
    };
    let locked = || KeychainRead::Failed(anyhow!("locked"));

    let mut cache = CredentialCache {
        had_login: true,
        ..CredentialCache::default()
    };
    for (seconds, expected) in [(0, 1), (1, 1), (29, 1), (30, 2), (59, 2), (60, 3)] {
        assert!(!read(&mut cache, seconds, locked));
        assert_eq!(reads.get(), expected, "at {seconds} seconds");
        assert!(!cache.loaded);
    }
    // No entry is an answer, and is remembered.
    assert!(!read(&mut cache, 90, || KeychainRead::NoEntry));
    assert!(cache.loaded && cache.keychain_rest.is_none());

    // A computer without a keychain that never had a login is not asked again.
    let mut never = CredentialCache::default();
    assert!(!read(&mut never, 0, locked));
    assert!(never.loaded && never.keychain_rest.is_none());
}
