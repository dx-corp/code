//! A terminal submits to the same workspace owner that Desktop observes.
#[cfg(unix)]
use anyhow::{Context, Result, bail};
use std::ffi::OsString;

pub(crate) async fn run(args: &[OsString]) -> anyhow::Result<()> {
    if args.is_empty() || args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: deixic-code live <prompt>\n\nStart a local turn you can continue in Desktop."
        );
        return Ok(());
    }
    #[cfg(unix)]
    return unix::run(args).await;
    #[cfg(not(unix))]
    {
        if args == ["--connect"] {
            println!("null");
            return Ok(());
        }
        anyhow::bail!("Live sessions are available on macOS and Linux");
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use maestro_local_host::path_utils::{atomic_private_write, maestro_home_dir};
    use maestro_runtime_gateway::{
        RuntimeGatewayConfig, generate_native_proxy_token, serve_listener,
    };
    use serde::{Deserialize, Serialize, de::DeserializeOwned};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::{
        fs::{self, DirBuilder, File, OpenOptions, TryLockError},
        io::Read,
        net::SocketAddrV4,
        os::unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
        path::{Path, PathBuf},
        process::{Command, Stdio},
        time::Duration,
    };
    use tokio::{net::TcpListener, time::Instant};

    const READY_WAIT: Duration = Duration::from_secs(15);
    const DISCOVERY: &str = "gateway.json";
    const DRAIN_PATH: &str = "/.well-known/evalops/remote-runner/drain";

    #[derive(Serialize, Deserialize)]
    struct Endpoint {
        address: SocketAddrV4,
        token: String,
        pid: u32,
    }

    impl Endpoint {
        fn base_url(&self) -> String {
            format!("http://{}", self.address)
        }

        fn valid(&self) -> bool {
            *self.address.ip() == std::net::Ipv4Addr::LOCALHOST
                && self.address.port() != 0
                && self.token.len() == 43
                && self
                    .token
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"-_".contains(&ch))
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Session {
        id: String,
        created_at: String,
    }

    fn private_dir(path: &Path, create: bool) -> Result<bool> {
        if create {
            match DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_dir() || !owned_by_user(&metadata) || metadata.mode() & 0o077 != 0 {
            bail!("Live session state must be a private directory owned by the current user");
        }
        Ok(true)
    }

    fn owned_by_user(metadata: &fs::Metadata) -> bool {
        // SAFETY: geteuid has no preconditions.
        metadata.uid() == unsafe { libc::geteuid() }
    }

    fn state_dir(workspace: &Path, create: bool) -> Result<Option<PathBuf>> {
        let home = maestro_home_dir().context("Maestro home directory is unavailable")?;
        let root = home.join("live-workspaces-v1");
        if !create && !root.try_exists()? {
            return Ok(None);
        }
        if create {
            fs::create_dir_all(&home)?;
        }
        let metadata = match fs::metadata(&home) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_dir() || !owned_by_user(&metadata) || metadata.mode() & 0o022 != 0 {
            bail!(
                "Maestro home directory must be owned by the current user and protected from other writers"
            );
        }
        if !private_dir(&root, create)? {
            return Ok(None);
        }
        let key = format!("{:x}", Sha256::digest(workspace.as_os_str().as_bytes()));
        let path = root.join(key);
        Ok(private_dir(&path, create)?.then_some(path))
    }

    fn owner_lock(state: &Path) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(state.join("owner.lock"))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || !owned_by_user(&metadata) || metadata.mode() & 0o077 != 0 {
            bail!("Live session owner lock is invalid");
        }
        Ok(file)
    }

    fn read_endpoint(state: &Path) -> Result<Option<Endpoint>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(state.join(DISCOVERY))
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || !owned_by_user(&metadata) || metadata.mode() & 0o077 != 0 {
            bail!("Live session endpoint record is invalid");
        }
        let mut record = Vec::new();
        file.take(1025).read_to_end(&mut record)?;
        let endpoint = serde_json::from_slice::<Endpoint>(&record)
            .ok()
            .filter(Endpoint::valid);
        if record.len() > 1024 || endpoint.is_none() {
            bail!("Live session endpoint record is malformed");
        }
        Ok(endpoint)
    }

    fn launch_owner(workspace: &Path) -> Result<()> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["live", "--owner"])
            .current_dir(workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe and this callback touches no shared state.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command
            .spawn()
            .context("Start the local live session owner")?;
        Ok(())
    }

    async fn connect(client: &reqwest::Client, workspace: &Path, state: &Path) -> Result<Endpoint> {
        let lock = owner_lock(state)?;
        let mut launched = false;
        let deadline = Instant::now() + READY_WAIT;
        loop {
            match lock.try_lock() {
                Ok(()) => {
                    if !launched {
                        match fs::remove_file(state.join(DISCOVERY)) {
                            Ok(()) => {}
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error.into()),
                        }
                        lock.unlock()?;
                        launch_owner(workspace)?;
                        launched = true;
                    } else {
                        lock.unlock()?;
                    }
                }
                Err(TryLockError::WouldBlock) => {
                    if let Some(endpoint) = read_endpoint(state)? {
                        let response = client
                            .get(format!("{}{DRAIN_PATH}", endpoint.base_url()))
                            .header("x-maestro-api-key", &endpoint.token)
                            .timeout(Duration::from_millis(500))
                            .send()
                            .await;
                        if let Ok(response) = response {
                            if response.status().is_success()
                                && response
                                    .json::<serde_json::Value>()
                                    .await
                                    .ok()
                                    .is_some_and(|status| status["draining"] == false)
                            {
                                return Ok(endpoint);
                            }
                        }
                    }
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
            if Instant::now() >= deadline {
                bail!("Local live session owner did not become ready");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn own(workspace: PathBuf, state: &Path) -> Result<()> {
        let lock = owner_lock(state)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let std::net::SocketAddr::V4(address) = listener.local_addr()? else {
            bail!("Local live session owner requires an IPv4 loopback listener");
        };
        let endpoint = Endpoint {
            address,
            token: generate_native_proxy_token()?,
            pid: std::process::id(),
        };
        let descriptor = state.join(DISCOVERY);
        atomic_private_write(&descriptor, &serde_json::to_vec(&endpoint)?)?;
        let config = RuntimeGatewayConfig::live_workspace(workspace, state, endpoint.token);
        let result = serve_listener(listener, config).await;
        let _ = fs::remove_file(descriptor);
        result
    }

    async fn post<T: DeserializeOwned>(
        client: &reqwest::Client,
        endpoint: &Endpoint,
        path: &str,
        request: serde_json::Value,
    ) -> Result<T> {
        let response = client
            .post(format!("{}{path}", endpoint.base_url()))
            .bearer_auth(&endpoint.token)
            .json(&request)
            .send()
            .await?;
        if !response.status().is_success() {
            let status = response.status();
            let message = response.json::<serde_json::Value>().await?;
            bail!("Live session returned {status}: {}", message["error"]);
        }
        Ok(response.json().await?)
    }

    pub(super) async fn run(args: &[OsString]) -> Result<()> {
        let workspace = dunce::canonicalize(std::env::current_dir()?)?;
        let desktop = args == ["--connect"];
        let owner = args == ["--owner"];
        let prompt = if desktop || owner {
            None
        } else {
            let words = if args.first().is_some_and(|arg| arg == "--") {
                &args[1..]
            } else {
                args
            };
            let prompt = words
                .iter()
                .map(|word| word.to_str().context("Live prompt must be UTF-8"))
                .collect::<Result<Vec<_>>>()?
                .join(" ");
            if prompt.trim().is_empty() || prompt.len() > 64 * 1024 {
                bail!("Provide a live prompt of 1 to 65536 bytes");
            }
            Some(prompt)
        };
        let Some(state) = state_dir(&workspace, !desktop && !owner)? else {
            if desktop {
                println!("null");
                return Ok(());
            }
            bail!("Live workspace state is unavailable");
        };
        if owner {
            return own(workspace, &state).await;
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(READY_WAIT)
            .build()?;
        let endpoint = connect(&client, &workspace, &state).await?;
        let Some(prompt) = prompt else {
            // Desktop main captures this pipe. The bearer never crosses into its renderer.
            if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                bail!("Live owner discovery requires a private pipe");
            }
            println!(
                "{}",
                json!({"baseUrl": endpoint.base_url(), "token": endpoint.token})
            );
            return Ok(());
        };
        let title: String = prompt.chars().take(80).collect();
        let session: Session =
            post(&client, &endpoint, "/api/sessions", json!({"title": title})).await?;
        let turn_id = generate_native_proxy_token()?;
        let accepted: serde_json::Value = post(
            &client,
            &endpoint,
            "/api/native/turns",
            json!({
                "sessionId": session.id,
                "sessionCreatedAt": session.created_at,
                "turnId": turn_id,
                "request": {"messages": [{"role": "user", "content": prompt}]}
            }),
        )
        .await
        .with_context(|| {
            format!(
                "Check session {} in Desktop before submitting again",
                session.id
            )
        })?;
        if accepted["turnId"] != turn_id || accepted["sessionId"] != session.id {
            bail!("Live session owner returned a different turn");
        }
        println!("Started live session {}.", session.id);
        println!(
            "Open this folder in Deixic Code Desktop and select the session from the conversation switcher."
        );
        Ok(())
    }
}
