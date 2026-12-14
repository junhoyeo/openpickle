use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use openpickle_acp::acp::serve_io;
use openpickle_acp::driver::{DriverConfig, PickleAcpDriver};
use openpickle_acp::format::normalize_phone;
use openpickle_acp::kakao_callback::{
    normalize_callback_input, normalize_redirect_input, open_browser,
};
use openpickle_acp::store::{AcpSession, SessionStore};
use openpickle_acp::t3::{default_t3_settings_path, register_in_t3_settings};
use openpickle_api::kakao::KakaoConfig;
use openpickle_api::stytch::{StytchConfig, StytchOAuthProvider};
use openpickle_api::{
    ClientOptions, ClientProfile, Credentials, KakaoLoginOutcome, PickleClient, SocialLoginOutcome,
    resolve_backend_endpoints,
};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = run(args).await {
        eprintln!("openpickle-acp: {err}");
        std::process::exit(1);
    }
}

async fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    // ACP hosts append terminal sign-in arguments to the configured server command.
    if matches!(args.as_slice(), [cmd, sub, ..] if cmd == "serve" && sub == "login") {
        return cmd_login(&args[2..]).await;
    }
    match args.first().map(String::as_str) {
        None | Some("serve") => {
            let store = SessionStore::open_default()?;
            let driver = Arc::new(PickleAcpDriver::new(DriverConfig::from_env(store)));
            let stdin = tokio::io::BufReader::new(tokio::io::stdin());
            let stdout = tokio::io::stdout();
            serve_io(driver, stdin, stdout).await?;
            Ok(())
        }
        Some("--version" | "-V" | "version") => {
            println!("openpickle-acp {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "-h" | "help") => {
            print_help();
            Ok(())
        }
        Some("login") => cmd_login(&args[1..]).await,
        Some("kakao-callback" | "oauth-callback") => cmd_kakao_callback(&args[1..]),
        Some("status") => cmd_status().await,
        Some("doctor") => cmd_doctor().await,
        Some("logout") => {
            let store = SessionStore::open_default()?;
            store.clear()?;
            println!("Signed out of OpenPickle ACP.");
            Ok(())
        }
        Some("install-t3") => cmd_install_t3(&args[1..]),
        Some(other) => Err(format!("unknown subcommand `{other}` (run with --help)").into()),
    }
}

fn print_help() {
    println!(
        "\
openpickle-acp {} — Native Rust ACP v1 server for Pickle (T3 Code / Zed / Omarchy)

USAGE:
  openpickle-acp [serve]                                             Run ACP v1 JSON-RPC 2.0 server on stdio
  openpickle-acp login [--method google|kakao|sms]                   Sign in and save an independent ACP session
  openpickle-acp status                      Verify session and list synced Pickle rooms
  openpickle-acp doctor                      Check backend resolver, build, Omarchy & T3 Code
  openpickle-acp logout                      Remove saved ACP session
  openpickle-acp install-t3 [OPTIONS]        Register openpickle-acp in T3 Code settings.json

INSTALL-T3 OPTIONS:
  --settings <PATH>    Path to T3 Code settings.json (default: $T3CODE_HOME/userdata/settings.json)
  --bin-path <PATH>    Executable path to register (default: current binary)
  --unregister         Remove pickle-acp from T3 Code settings.json
  --dry-run            Preview changes without modifying settings.json",
        env!("CARGO_PKG_VERSION")
    );
}

fn flag_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    for (idx, arg) in args.iter().enumerate() {
        if let Some(val) = arg.strip_prefix(&prefix) {
            return Some(val);
        }
        if arg == name {
            return args.get(idx + 1).map(String::as_str);
        }
    }
    None
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn prompt_line(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

async fn cmd_login(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let method = flag_value(args, "--method").unwrap_or("sms");
    let store = SessionStore::open_default()?;
    let base_url = std::env::var("PICKLE_API_URL")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());

    match method {
        "sms" => {
            let raw_phone = match flag_value(args, "--phone") {
                Some(p) => p.to_owned(),
                None => prompt_line("Phone number (e.g. 010-1234-5678 or +821012345678): ")?,
            };
            let phone = normalize_phone(&raw_phone)
                .ok_or("Invalid phone number. Use e.g. 010-1234-5678 or +821012345678.")?;
            let device_id = uuid::Uuid::new_v4().to_string().to_uppercase();
            let client = PickleClient::new(ClientOptions {
                credentials: Credentials::SignedOut,
                device_id: Some(device_id.clone()),
                profile: ClientProfile::from_env(),
                base_url: base_url.clone(),
                ..Default::default()
            })?;

            match client.request_phone_code(&phone, None, None).await {
                Ok(requested) => {
                    println!(
                        "Sent 6-digit verification code to {phone} (expires in {}s).",
                        requested.expires_in
                    );
                    let raw_code = prompt_line("6-digit SMS code: ")?;
                    let code: String = raw_code.chars().filter(char::is_ascii_digit).collect();
                    if code.len() != 6 {
                        return Err("Verification code must be 6 digits.".into());
                    }
                    let issued = client
                        .verify_phone_code(&requested.pending_id, &code)
                        .await?;
                    store.save(&AcpSession {
                        login_session_token: issued.login_session_token,
                        access_token: Some(issued.login_session_jwt),
                        expires_at: Some(issued.expires_at.clone()),
                        user_id: Some(issued.user_id.clone()),
                        device_id,
                        base_url,
                    })?;
                    println!(
                        "Signed in to Pickle as {} (session expires {}).",
                        issued.user_id, issued.expires_at
                    );
                    Ok(())
                }
                Err(err) if err.api().is_some_and(|api| api.is_phone_taken_kakao()) => {
                    println!(
                        "This phone number is linked to a Kakao sign-in (409 phone_taken)."
                    );
                    println!("Switching to Kakao OAuth sign-in...");
                    login_kakao(&store, base_url).await
                }
                Err(err) if err.api().is_some_and(|api| api.is_phone_taken()) => {
                    Err(
                        "This phone number is linked to a social sign-in. Try the linked Google or Kakao account."
                            .into(),
                    )
                }
                Err(err) => Err(err.into()),
            }
        }
        "kakao" => login_kakao(&store, base_url).await,
        "google" => login_stytch(&store, base_url, StytchOAuthProvider::Google).await,
        other => Err(format!(
            "unsupported login method `{other}` (use `google`, `kakao`, or `sms`)"
        )
        .into()),
    }
}

async fn login_kakao(
    store: &SessionStore,
    base_url: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut config = KakaoConfig::default();
    if let Ok(val) = std::env::var("PICKLE_KAKAO_CLIENT_ID")
        && !val.trim().is_empty()
    {
        config.redirect_uri = format!("kakao{}://oauth", val.trim());
        config.client_id = val.trim().to_owned();
    }
    if let Ok(val) = std::env::var("PICKLE_KAKAO_REDIRECT_URI")
        && !val.trim().is_empty()
    {
        config.redirect_uri = val.trim().to_owned();
    }

    let device_id = uuid::Uuid::new_v4().to_string().to_uppercase();
    let client = PickleClient::new(ClientOptions {
        credentials: Credentials::SignedOut,
        device_id: Some(device_id.clone()),
        profile: ClientProfile::from_env(),
        base_url: base_url.clone(),
        ..Default::default()
    })?;
    let pending = client.request_kakao_authorize_url(&config)?;

    #[cfg(target_os = "linux")]
    let guard = openpickle_acp::kakao_callback::linux::CallbackGuard::start(&config).ok();

    println!("Open this URL in your browser to sign in with Kakao:\n");
    println!("  {}\n", pending.url);
    if open_browser(&pending.url) {
        println!("Opened browser automatically.");
    }
    println!(
        "Waiting for redirect ({}) — or paste the redirect URL / code here and press Enter:",
        config.redirect_uri
    );

    let (stdin_tx, mut stdin_rx) = tokio::sync::oneshot::channel::<String>();
    std::thread::spawn(move || {
        let mut line = String::new();
        if io::stdin().lock().read_line(&mut line).is_ok() {
            let _ = stdin_tx.send(line);
        }
    });

    #[cfg(target_os = "linux")]
    let has_callback_listener = guard.is_some();
    #[cfg(not(target_os = "linux"))]
    let has_callback_listener = false;

    let mut stdin_open = true;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);

    let raw_input = loop {
        #[cfg(target_os = "linux")]
        if let Some(ref g) = guard
            && let Some(url) = g.try_recv()
        {
            println!("Received browser callback automatically.");
            break url;
        }
        if stdin_open {
            match stdin_rx.try_recv() {
                Ok(line) if !line.trim().is_empty() => break line,
                Ok(_) | Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    stdin_open = false;
                    if !has_callback_listener {
                        return Err("Kakao sign-in cancelled (stdin closed).".into());
                    }
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("Timed out waiting for Kakao OAuth callback.".into());
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    };

    #[cfg(target_os = "linux")]
    drop(guard);

    let normalized = normalize_callback_input(&raw_input, &config);
    let code = config.parse_code(&normalized)?;
    let id_token = client
        .exchange_kakao_code(&config, &code, &pending.verifier)
        .await?;
    let outcome = client.login_with_kakao_id_token(&id_token).await?;
    let KakaoLoginOutcome::Issued(issued) = outcome else {
        return Err(
            "Kakao sign-in requires phone verification. Run `openpickle-acp login --method sms` instead."
                .into(),
        );
    };

    store.save(&AcpSession {
        login_session_token: issued.login_session_token,
        access_token: Some(issued.login_session_jwt),
        expires_at: Some(issued.expires_at.clone()),
        user_id: Some(issued.user_id.clone()),
        device_id,
        base_url,
    })?;
    println!(
        "Signed in to Pickle via Kakao as {} (session expires {}).",
        issued.user_id, issued.expires_at
    );
    Ok(())
}

async fn login_stytch(
    store: &SessionStore,
    base_url: Option<String>,
    provider: StytchOAuthProvider,
) -> Result<(), Box<dyn std::error::Error>> {
    let config = StytchConfig::from_env();
    let device_id = uuid::Uuid::new_v4().to_string().to_uppercase();
    let client = PickleClient::new(ClientOptions {
        credentials: Credentials::SignedOut,
        device_id: Some(device_id.clone()),
        profile: ClientProfile::from_env(),
        base_url: base_url.clone(),
        ..Default::default()
    })?;
    let pending = client.request_stytch_authorize_url(&config, provider)?;

    #[cfg(target_os = "linux")]
    let guard =
        openpickle_acp::kakao_callback::linux::CallbackGuard::start_for_scheme(config.scheme())
            .ok();

    let label = provider.display_name();
    println!("Open this URL in your browser to sign in with {label}:\n");
    println!("  {}\n", pending.url);
    if open_browser(&pending.url) {
        println!("Opened browser automatically.");
    }
    println!(
        "Waiting for redirect ({}) — or paste the redirect URL / token here and press Enter:",
        config.redirect_uri
    );

    let (stdin_tx, mut stdin_rx) = tokio::sync::oneshot::channel::<String>();
    std::thread::spawn(move || {
        let mut line = String::new();
        if io::stdin().lock().read_line(&mut line).is_ok() {
            let _ = stdin_tx.send(line);
        }
    });

    #[cfg(target_os = "linux")]
    let has_callback_listener = guard.is_some();
    #[cfg(not(target_os = "linux"))]
    let has_callback_listener = false;

    let mut stdin_open = true;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);

    let raw_input = loop {
        #[cfg(target_os = "linux")]
        if let Some(ref g) = guard
            && let Some(url) = g.try_recv()
        {
            println!("Received browser callback automatically.");
            break url;
        }
        if stdin_open {
            match stdin_rx.try_recv() {
                Ok(line) if !line.trim().is_empty() => break line,
                Ok(_) | Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    stdin_open = false;
                    if !has_callback_listener {
                        return Err(format!("{label} sign-in cancelled (stdin closed).").into());
                    }
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("Timed out waiting for {label} OAuth callback.").into());
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    };

    #[cfg(target_os = "linux")]
    drop(guard);

    let normalized = normalize_redirect_input(&raw_input, &config.redirect_uri);
    let oauth_token = config.parse_token(&normalized)?;
    let session_jwt = client
        .exchange_stytch_token(&config, &oauth_token, &pending.verifier)
        .await?;
    let outcome = client.login_with_stytch_session(&session_jwt).await?;
    let SocialLoginOutcome::Issued(issued) = outcome else {
        return Err(format!(
            "{label} account was not linked to an existing Pickle account (phone_verification_required). Make sure you signed in with the same {label} account used on your phone."
        )
        .into());
    };

    store.save(&AcpSession {
        login_session_token: issued.login_session_token,
        access_token: Some(issued.login_session_jwt),
        expires_at: Some(issued.expires_at.clone()),
        user_id: Some(issued.user_id.clone()),
        device_id,
        base_url,
    })?;
    println!(
        "Signed in to Pickle via {label} as {} (session expires {}).",
        issued.user_id, issued.expires_at
    );
    Ok(())
}

fn cmd_kakao_callback(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let Some(url) = args.first() else {
        return Err("missing callback URL".into());
    };
    #[cfg(target_os = "linux")]
    {
        openpickle_acp::kakao_callback::linux::forward_callback(url)?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = url;
        Err("kakao-callback forwarding is only used on Linux".into())
    }
}

async fn cmd_status() -> Result<(), Box<dyn std::error::Error>> {
    let store = SessionStore::open_default()?;
    let driver = PickleAcpDriver::new(DriverConfig::from_env(store.clone()));
    let Some(client) = driver.build_client().map_err(|e| e.message)? else {
        println!("Not signed in. Run `openpickle-acp login`.");
        return Ok(());
    };
    let synced = client.sync().await?;
    println!("Signed in ({} synced rooms)", synced.rooms.len());
    if let Ok(ch) = client.get_character().await {
        println!(
            "Character: {} (Lv.{}, Energy {}%, Jellies {})",
            ch.name, ch.status.level, ch.status.energy_pct, ch.status.jelly_count
        );
    }
    for room in &synced.rooms {
        println!(
            "  - {} [{}] {} (unread={}, observer={}, role={})",
            room.room_id, room.kind, room.title, room.unread, room.observer, room.role
        );
    }
    println!("Session store: {}", store.session_path().display());
    Ok(())
}

async fn cmd_doctor() -> Result<(), Box<dyn std::error::Error>> {
    let profile = ClientProfile::from_env();
    println!("openpickle-acp {}", env!("CARGO_PKG_VERSION"));
    println!(
        "Client profile: v{} build {} ({}, {})",
        profile.app_version, profile.app_build, profile.platform, profile.timezone
    );

    match resolve_backend_endpoints(None).await {
        Ok(ep) => {
            println!(
                "Backend resolver: OK (released_build={}, character_api={})",
                ep.released_build.as_deref().unwrap_or("unknown"),
                ep.character_api.as_deref().unwrap_or("default")
            );
        }
        Err(err) => println!("Backend resolver: WARNING ({err})"),
    }

    let store = SessionStore::open_default()?;
    let session_exists = store.session_path().exists();
    println!(
        "ACP session: {} ({})",
        store.session_path().display(),
        if session_exists {
            "present"
        } else {
            "not signed in"
        }
    );

    if let Ok(settings) = default_t3_settings_path() {
        let state = if settings.exists() {
            let has_entry = std::fs::read_to_string(&settings)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| v.get("providerInstances")?.get("pickle-acp").cloned())
                .is_some();
            if has_entry {
                "registered"
            } else {
                "found, not registered (run `openpickle-acp install-t3`)"
            }
        } else {
            "not found"
        };
        println!("T3 Code settings: {} ({state})", settings.display());
    }

    let omarchy_candidates = [
        dirs::state_dir().map(|d| d.join("omarchy/current/theme/colors.toml")),
        dirs::config_dir().map(|d| d.join("omarchy/current/theme/colors.toml")),
    ];
    if let Some(found) = omarchy_candidates
        .into_iter()
        .flatten()
        .find(|p| p.exists())
    {
        println!("Omarchy theme: detected at {}", found.display());
    } else {
        println!("Omarchy theme: not detected (using default palette)");
    }

    Ok(())
}

fn cmd_install_t3(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let settings_path = match flag_value(args, "--settings") {
        Some(p) => PathBuf::from(p),
        None => default_t3_settings_path()?,
    };
    let bin_path = match flag_value(args, "--bin-path") {
        Some(p) => PathBuf::from(p),
        None => std::env::current_exe()?,
    };
    let unregister = has_flag(args, "--unregister");
    let dry_run = has_flag(args, "--dry-run");

    let res = register_in_t3_settings(&settings_path, &bin_path, unregister, dry_run)?;
    if dry_run {
        println!(
            "[dry-run] Would {} `{}` ({}) in {}",
            if unregister { "unregister" } else { "register" },
            res.provider_id,
            res.command_path.display(),
            res.settings_path.display()
        );
    } else if res.changed {
        println!(
            "{} `{}` -> {} in {}",
            if unregister {
                "Unregistered"
            } else {
                "Registered"
            },
            res.provider_id,
            res.command_path.display(),
            res.settings_path.display()
        );
        if let Some(backup) = res.backup_path {
            println!("Backup written to {}", backup.display());
        }
    } else {
        println!("No changes needed in {}.", res.settings_path.display());
    }
    Ok(())
}
