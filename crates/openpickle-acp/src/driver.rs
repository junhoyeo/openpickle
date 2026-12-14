//! Pickle ACP driver backed directly by [`openpickle_api::PickleClient`].

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt as _;
use openpickle_api::attachment::AttachmentFile;
use openpickle_api::events::{ChatEvent, PickleEvent, RoomEvent};
use openpickle_api::{
    AgentRequest, CardState, ChatRequestAnswer, ClientOptions, ClientProfile, Credentials, Error,
    HandoffItem, HistoryItem, LoginSession, PickleClient, Room, SendMessageOptions,
    resolve_backend_endpoints,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, OwnedMutexGuard, watch};

use crate::acp::{
    AcpAgent, AcpError, AvailableCommand, AvailableCommandInput, BoxFuture, ImplementationInfo,
    PermissionOption, PermissionOutcome, PlanEntry, PromptContext, SessionConfigOption,
    SessionConfigSelectOption, SessionHandle, SessionInfo, SessionSetup, StopReason,
};
use crate::converter;
use crate::format::{clean_pickle_text, parse_t3_prompt};
use crate::store::SessionStore;

const DEAD_CARD_STATES: &[&str] = &[
    "answered",
    "expired",
    "cancelled",
    "canceled",
    "resolved",
    "dismissed",
    "superseded",
];

const TERMINAL_HANDOFF_STATES: &[&str] = &[
    "done",
    "completed",
    "canceled",
    "cancelled",
    "failed",
    "error",
    "aborted",
    "expired",
];

const FAILED_HANDOFF_STATES: &[&str] = &[
    "failed",
    "error",
    "aborted",
    "expired",
    "cancelled",
    "canceled",
];

#[derive(Clone, Debug)]
pub struct DriverConfig {
    pub store: SessionStore,
    pub base_url_override: Option<String>,
    pub turn_timeout: Duration,
    pub handoff_timeout: Duration,
    pub settle_quiet: Duration,
    pub subagent_settle_quiet: Duration,
    pub poll_interval: Duration,
    pub handoff_poll_interval: Duration,
}

impl DriverConfig {
    pub fn from_env(store: SessionStore) -> Self {
        let base_url_override = std::env::var("PICKLE_API_URL")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        Self {
            store,
            base_url_override,
            turn_timeout: Duration::from_secs(300),
            handoff_timeout: Duration::from_secs(1200),
            settle_quiet: Duration::from_secs(4),
            subagent_settle_quiet: Duration::from_secs(15),
            poll_interval: Duration::from_secs(2),
            handoff_poll_interval: Duration::from_secs(3),
        }
    }
}

struct DriverState {
    client: Option<PickleClient>,
    rooms: Vec<Room>,
    session_rooms: HashMap<String, String>,
    session_last_seq: HashMap<(String, String), i64>,
}

struct ActiveHandoff {
    tc_id: String,
    title: String,
    name: String,
    last_status_text: Option<String>,
    last_plan: Option<Vec<PlanEntry>>,
    missing_polls: u8,
    finished: bool,
}

struct TurnTracker {
    emitted_by_msg: HashMap<String, String>,
    pending_partials: HashSet<String>,
    final_messages: HashSet<String>,
    emitted_attachments: HashSet<String>,
    handled_requests: HashSet<String>,
    seen_subagents: HashSet<String>,
    delegated_from: Option<String>,
}

pub struct PickleAcpDriver {
    config: DriverConfig,
    state: Arc<Mutex<DriverState>>,
    room_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl PickleAcpDriver {
    pub fn new(config: DriverConfig) -> Self {
        Self {
            config,
            state: Arc::new(Mutex::new(DriverState {
                client: None,
                rooms: Vec::new(),
                session_rooms: HashMap::new(),
                session_last_seq: HashMap::new(),
            })),
            room_locks: Mutex::new(HashMap::new()),
        }
    }

    #[doc(hidden)]
    pub async fn session_state_counts(&self) -> (usize, usize) {
        let st = self.state.lock().await;
        (st.session_rooms.len(), st.session_last_seq.len())
    }

    async fn room_lock(&self, room_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.room_locks.lock().await;
        locks
            .entry(room_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    async fn acquire_room_lock(
        &self,
        room_id: &str,
        ctx: &mut PromptContext,
    ) -> Option<OwnedMutexGuard<()>> {
        if *ctx.cancel.borrow() {
            return None;
        }
        let room_mutex = self.room_lock(room_id).await;
        if let Ok(guard) = room_mutex.clone().try_lock_owned() {
            return Some(guard);
        }
        ctx.handle.send_thought(
            "Another prompt is active in this Pickle room; queued and waiting for turn...\n",
        );
        let lock_fut = room_mutex.lock_owned();
        tokio::pin!(lock_fut);
        loop {
            tokio::select! {
                biased;
                changed = ctx.cancel.changed() => {
                    if changed.is_err() || *ctx.cancel.borrow() {
                        return None;
                    }
                }
                guard = &mut lock_fut => {
                    return Some(guard);
                }
            }
        }
    }

    pub fn build_client(&self) -> Result<Option<PickleClient>, AcpError> {
        let env_session = std::env::var("PICKLE_SESSION_TOKEN")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let env_access = std::env::var("PICKLE_ACCESS_TOKEN")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());

        let stored = self.config.store.load().map_err(|err| {
            AcpError::auth_required(format!(
                "Could not read local Pickle ACP session ({err}). Sign in again with `openpickle-acp login`."
            ))
        })?;

        let base_url = self
            .config
            .base_url_override
            .clone()
            .or_else(|| stored.as_ref().and_then(|s| s.base_url.clone()));
        let device_id = stored
            .as_ref()
            .map(|s| s.device_id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string().to_uppercase());

        let credentials = if let Some(token) = env_session {
            let store = self.config.store.clone();
            let dev = device_id.clone();
            let base = base_url.clone();
            let mut session = LoginSession::new(token, move |refresh| {
                store.save_rotation(
                    &refresh.login_session_token,
                    &refresh.login_session_jwt,
                    &refresh.expires_at,
                    &dev,
                    base.as_deref(),
                )
            });
            if let Some(jwt) = env_access {
                session = session.with_access_token(jwt);
            }
            Credentials::LoginSession(session)
        } else if let Some(jwt) = env_access {
            Credentials::AccessToken(jwt)
        } else if let Some(saved) = stored {
            let store = self.config.store.clone();
            let dev = saved.device_id.clone();
            let base = base_url.clone();
            let lock_store = store.clone();
            let lock_dev = dev.clone();
            let lock_base = base.clone();
            let mut session = LoginSession::new(saved.login_session_token, move |refresh| {
                store.save_rotation(
                    &refresh.login_session_token,
                    &refresh.login_session_jwt,
                    &refresh.expires_at,
                    &dev,
                    base.as_deref(),
                )
            })
            .with_external_locker(move || {
                lock_store.lock_for_refresh(lock_dev.clone(), lock_base.clone())
            });
            if let Some(jwt) = saved.access_token {
                session = session.with_access_token(jwt);
            }
            Credentials::LoginSession(session)
        } else {
            return Ok(None);
        };

        let client = PickleClient::new(ClientOptions {
            credentials,
            device_id: Some(device_id),
            profile: ClientProfile::from_env(),
            base_url,
            ..Default::default()
        })
        .map_err(|err| AcpError::internal(format!("Failed to initialize PickleClient: {err}")))?;
        Ok(Some(client))
    }

    async fn ensure_synced(&self) -> Result<(PickleClient, Vec<Room>), AcpError> {
        let client = {
            let mut st = self.state.lock().await;
            if let Some(existing) = &st.client {
                existing.clone()
            } else {
                let Some(created) = self.build_client()? else {
                    return Err(AcpError::auth_required(
                        "Pickle is not signed in. Use Settings -> Providers -> Sign in, or run `openpickle-acp login`.",
                    ));
                };
                st.client = Some(created.clone());
                created
            }
        };

        let synced = client.sync().await.map_err(map_pickle_error)?;
        let mut st = self.state.lock().await;
        st.rooms = synced.rooms.clone();
        Ok((client, synced.rooms))
    }

    fn available_commands() -> Vec<AvailableCommand> {
        vec![
            AvailableCommand {
                name: "status".into(),
                description: "Show Pickle account, room, and character status".into(),
                input: None,
            },
            AvailableCommand {
                name: "rooms".into(),
                description: "List all synced Pickle rooms".into(),
                input: None,
            },
            AvailableCommand {
                name: "handoffs".into(),
                description: "List active and recent Pickle tasks & phone calls".into(),
                input: None,
            },
            AvailableCommand {
                name: "search".into(),
                description: "Search Pickle messages".into(),
                input: Some(AvailableCommandInput {
                    hint: "query".into(),
                }),
            },
            AvailableCommand {
                name: "history".into(),
                description: "Show recent messages from the active room".into(),
                input: None,
            },
            AvailableCommand {
                name: "doctor".into(),
                description: "Check Pickle backend endpoint resolver and build health".into(),
                input: None,
            },
        ]
    }

    fn room_label(room: &Room) -> String {
        let short_id = |id: &str| -> String { id.chars().take(8).collect() };
        let base = if !room.title.trim().is_empty() {
            room.title.trim().to_owned()
        } else if let Some(peer) = &room.peer {
            let char_name = peer.character_name.trim();
            let disp_name = peer.display_name.trim();
            let handle = peer.handle.trim();
            if !char_name.is_empty() && !disp_name.is_empty() && char_name != disp_name {
                format!("{char_name} ({disp_name})")
            } else if !char_name.is_empty() {
                char_name.to_owned()
            } else if !disp_name.is_empty() {
                disp_name.to_owned()
            } else if !handle.is_empty() {
                format!("@{handle}")
            } else if !room.kind.is_empty() {
                format!("{} ({})", room.kind, short_id(&room.room_id))
            } else {
                room.room_id.clone()
            }
        } else if room.kind == "character" {
            "Pickle".to_owned()
        } else if !room.kind.is_empty() {
            format!("{} ({})", room.kind, short_id(&room.room_id))
        } else {
            room.room_id.clone()
        };
        if room.kind == "character" {
            format!("{base} (Main)")
        } else {
            base
        }
    }

    fn build_config_options(rooms: &[Room], selected_room_id: &str) -> Vec<SessionConfigOption> {
        let mut opts: Vec<SessionConfigSelectOption> = rooms
            .iter()
            .filter(|r| !r.observer)
            .map(|r| SessionConfigSelectOption {
                value: r.room_id.clone(),
                name: Self::room_label(r),
                description: Some(format!("kind: {}", r.kind)),
            })
            .collect();
        if opts.is_empty() {
            opts.push(SessionConfigSelectOption {
                value: selected_room_id.to_owned(),
                name: "Pickle Character".into(),
                description: Some("Main room".into()),
            });
        }
        let current_value = if opts.iter().any(|o| o.value == selected_room_id) {
            selected_room_id.to_owned()
        } else {
            opts[0].value.clone()
        };
        vec![SessionConfigOption {
            id: "model".into(),
            name: "Pickle Room".into(),
            description: Some("Select which Pickle conversation room to message".into()),
            category: Some("model".into()),
            option_type: "select".into(),
            current_value,
            options: opts,
        }]
    }

    fn listed_room<'a>(session_id: &str, rooms: &'a [Room]) -> Option<&'a Room> {
        let room_id = session_id.strip_prefix("pickle:")?;
        rooms.iter().find(|room| room.room_id == room_id)
    }

    async fn handle_slash_command(
        &self,
        client: &PickleClient,
        room_id: &str,
        user_text: &str,
        ctx: &PromptContext,
    ) -> Result<bool, AcpError> {
        let trimmed = user_text.trim();
        let Some(without_slash) = trimmed.strip_prefix('/') else {
            return Ok(false);
        };
        let mut parts = without_slash.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
        let arg = parts.next().unwrap_or("").trim();

        match cmd.as_str() {
            "status" => {
                let synced = client.sync().await.map_err(map_pickle_error)?;
                let character = client.get_character().await.ok();
                let mut lines = vec![
                    format!(
                        "**OpenPickle ACP Connected** (`{}`)",
                        self.config
                            .base_url_override
                            .as_deref()
                            .unwrap_or(openpickle_api::DEFAULT_BASE_URL)
                    ),
                    format!("- Active Room: `{room_id}`"),
                    format!("- Synced Rooms: {}", synced.rooms.len()),
                    format!(
                        "- Client Build: `{}` (`v{}`)",
                        client.profile().app_build,
                        client.profile().app_version
                    ),
                ];
                if let Some(ch) = character {
                    lines.push(format!(
                        "- Character: **{}** (Lv.{}, Energy {}%, Jellies {})",
                        ch.name, ch.status.level, ch.status.energy_pct, ch.status.jelly_count
                    ));
                }
                ctx.handle.send_text(&lines.join("\n"), None);
                Ok(true)
            }
            "rooms" => {
                let (_, rooms) = self.ensure_synced().await?;
                let lines: Vec<String> = rooms
                    .iter()
                    .map(|r| {
                        let access = if r.observer { ", read-only" } else { "" };
                        format!(
                            "- `{}` · **{}** (kind={}, unread={}{})",
                            r.room_id,
                            Self::room_label(r),
                            r.kind,
                            r.unread,
                            access
                        )
                    })
                    .collect();
                let reply = if lines.is_empty() {
                    "No rooms found.".to_owned()
                } else {
                    lines.join("\n")
                };
                ctx.handle.send_text(&reply, None);
                Ok(true)
            }
            "handoffs" => {
                let screen = client.get_handoffs().await.map_err(map_pickle_error)?;
                let mut lines = vec![format!(
                    "**Pickle Handoffs** (active: {}, recent: {})",
                    screen.active_count, screen.recent_count
                )];
                for item in screen
                    .active_items
                    .iter()
                    .chain(screen.recent_items.iter())
                    .take(10)
                {
                    lines.push(format!(
                        "- [{}] **{}** (`{}`){}",
                        item.state,
                        item.title,
                        item.name,
                        item.subtitle
                            .as_deref()
                            .map(|s| format!(" — {s}"))
                            .unwrap_or_default()
                    ));
                }
                ctx.handle.send_text(&lines.join("\n"), None);
                Ok(true)
            }
            "search" => {
                if arg.is_empty() {
                    ctx.handle.send_text("Usage: `/search <query>`", None);
                    return Ok(true);
                }
                let res = client
                    .search_messages(arg)
                    .await
                    .map_err(map_pickle_error)?;
                let lines: Vec<String> = res
                    .items
                    .iter()
                    .take(15)
                    .map(|item| {
                        let snippet: String =
                            item.segments.iter().map(|s| s.text.as_str()).collect();
                        format!("- #{} ({}) {}", item.seq, item.date_label, snippet.trim())
                    })
                    .collect();
                let reply = if lines.is_empty() {
                    "No matching messages.".to_owned()
                } else {
                    lines.join("\n")
                };
                ctx.handle.send_text(&reply, None);
                Ok(true)
            }
            "history" => {
                let history = client
                    .get_history(room_id)
                    .await
                    .map_err(map_pickle_error)?;
                let start = history.messages.len().saturating_sub(10);
                let lines: Vec<String> = history.messages[start..]
                    .iter()
                    .filter_map(|item| {
                        let text = converter::render_pickle_message(
                            item.text.as_deref().unwrap_or(""),
                            item.app_references.as_ref(),
                        );
                        if text.is_empty() {
                            None
                        } else {
                            Some(format!("**{}**: {text}", item.role))
                        }
                    })
                    .collect();
                let reply = if lines.is_empty() {
                    "No recent messages.".to_owned()
                } else {
                    lines.join("\n\n")
                };
                ctx.handle.send_text(&reply, None);
                Ok(true)
            }
            "doctor" => {
                let mut lines = vec![format!(
                    "- Client Profile: `v{}` build `{}`",
                    client.profile().app_version,
                    client.profile().app_build
                )];
                match resolve_backend_endpoints(None).await {
                    Ok(ep) => {
                        lines.push(format!(
                            "- Resolver: OK (`released_build={}`, `character_api={}`)",
                            ep.released_build.as_deref().unwrap_or("unknown"),
                            ep.character_api.as_deref().unwrap_or("default")
                        ));
                    }
                    Err(err) => {
                        lines.push(format!("- Resolver: unreachable ({err})"));
                    }
                }
                ctx.handle.send_text(&lines.join("\n"), None);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_agent_request(
        &self,
        client: &PickleClient,
        request_id: &str,
        req: &AgentRequest,
        handle: &SessionHandle,
        cancel: &mut watch::Receiver<bool>,
        delegated_from: Option<&str>,
    ) {
        let question = clean_pickle_text(req.question.as_deref().unwrap_or(""));
        let service = req.service.as_deref().or(req.site.as_deref()).unwrap_or("");

        match req.kind.as_str() {
            "choice" => {
                let Some(raw_opts) = req.options.as_ref().filter(|o| !o.is_empty()) else {
                    if !question.is_empty() {
                        handle.send_text(&format!("\n\n> **Pickle asks:** {question}"), None);
                    }
                    return;
                };
                // Put recommended option first when provided.
                let mut indexed: Vec<(usize, &openpickle_api::RequestOption)> =
                    raw_opts.iter().enumerate().collect();
                if let Some(rec) = req.recommended.and_then(|r| usize::try_from(r).ok())
                    && rec < indexed.len()
                {
                    let item = indexed.remove(rec);
                    indexed.insert(0, item);
                }
                let perm_options: Vec<PermissionOption> = indexed
                    .iter()
                    .map(|(orig_idx, opt)| {
                        let is_rec = req.recommended == Some(*orig_idx as i64);
                        let label = clean_pickle_text(&opt.label);
                        PermissionOption {
                            option_id: opt.id.clone(),
                            name: if is_rec {
                                format!("{label} (Recommended)")
                            } else {
                                label
                            },
                            kind: "allow_once".into(),
                        }
                    })
                    .collect();

                let title = if question.is_empty() {
                    "Pickle asks you to choose an option".to_owned()
                } else {
                    question.clone()
                };
                let outcome = handle
                    .request_permission(
                        &format!("pickle-req-{request_id}"),
                        &title,
                        Some(json!({ "kind": "choice", "requestId": request_id })),
                        perm_options,
                        cancel,
                    )
                    .await;
                if let PermissionOutcome::Selected { option_id } = outcome
                    && !*cancel.borrow()
                    && client
                        .answer_chat_request(request_id, &ChatRequestAnswer::option(option_id))
                        .await
                        .is_err()
                {
                    handle.send_text("\n\n> Could not confirm the choice. Check its status in the Pickle mobile app.", None);
                }
            }
            "card" => {
                // High-risk confirmation (payment, outbound message, phone call, account change).
                // Never auto-approve: always request explicit human permission in T3 Code.
                let base_title = if question.is_empty() {
                    "Pickle requests confirmation before acting".to_owned()
                } else {
                    question.clone()
                };
                let title = match delegated_from {
                    Some(source) => format!("[Delegated from T3 thread {source}] {base_title}"),
                    None => base_title,
                };
                let mut raw_input = json!({
                    "kind": "card",
                    "service": service,
                    "requestId": request_id,
                });
                if let Some(source) = delegated_from {
                    raw_input["delegatedFrom"] = json!(source);
                }
                let outcome = handle
                    .request_permission(
                        &format!("pickle-card-{request_id}"),
                        &title,
                        Some(raw_input),
                        vec![
                            PermissionOption {
                                option_id: "approve".into(),
                                name: "Approve".into(),
                                kind: "allow_once".into(),
                            },
                            PermissionOption {
                                option_id: "cancel".into(),
                                name: "Deny / Cancel".into(),
                                kind: "reject_once".into(),
                            },
                        ],
                        cancel,
                    )
                    .await;
                if let PermissionOutcome::Selected { option_id } = outcome
                    && !*cancel.borrow()
                    && client
                        .answer_chat_request(request_id, &ChatRequestAnswer::action(option_id))
                        .await
                        .is_err()
                {
                    handle.send_text("\n\n> Could not confirm that Pickle received the answer. Check the request in the Pickle mobile app.", None);
                }
            }
            "login" => {
                let target = if service.is_empty() {
                    "the requested site"
                } else {
                    service
                };
                let mut note = format!(
                    "\n\n> **Login required ({target})**: T3 Code cannot render Pickle's native login/vault window directly. Please complete sign-in inside the Pickle phone app (never paste passwords in chat), then send a follow-up message."
                );
                let live_url = client
                    .get_chat_request_live_view(request_id)
                    .await
                    .ok()
                    .and_then(|live| extract_live_view_url(&live).map(str::to_owned));
                if let Some(url) = live_url.as_deref() {
                    note.push_str(&format!("\n> Live view: {url}"));
                }
                handle.send_text(&note, None);
                if let Some(url) = live_url.as_deref() {
                    converter::emit_live_view_link(
                        handle,
                        url,
                        "login",
                        &format!("Login live view ({target})"),
                        Some(request_id),
                    );
                }
            }
            "browser" => {
                let mut note = String::from(
                    "\n\n> **Browser handoff requested**: T3 Code cannot render Pickle's interactive browser sheet directly. Please complete the browser step inside the Pickle phone app.",
                );
                let live_url = client
                    .get_chat_request_live_view(request_id)
                    .await
                    .ok()
                    .and_then(|live| extract_live_view_url(&live).map(str::to_owned));
                if let Some(url) = live_url.as_deref() {
                    note.push_str(&format!("\n> Live view: {url}"));
                }
                handle.send_text(&note, None);
                if let Some(url) = live_url.as_deref() {
                    converter::emit_live_view_link(
                        handle,
                        url,
                        "browser",
                        "Pickle browser live view",
                        Some(request_id),
                    );
                }
            }
            "otp" => {
                handle.send_text(
                    "\n\n> **OTP requested**: Enter the verification code only in the Pickle mobile app. Do not share it in this chat.",
                    None,
                );
            }
            other => {
                let msg = if question.is_empty() {
                    format!("Pickle requested interactive input (`{other}`). Check the Pickle app.")
                } else {
                    format!("Pickle ({other}): {question}")
                };
                handle.send_text(&format!("\n\n> {msg}"), None);
            }
        }
    }
}

fn extract_live_view_url(live: &Value) -> Option<&str> {
    ["url", "live_view_url", "liveUrl", "browser_url"]
        .into_iter()
        .find_map(|key| live.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_card_dead(item: &HistoryItem, card_states: &[CardState]) -> bool {
    if let Some(state) = item.state.as_deref()
        && DEAD_CARD_STATES.contains(&state.to_ascii_lowercase().as_str())
    {
        return true;
    }
    card_states.iter().any(|cs| {
        (cs.id == item.id || cs.seq == item.seq)
            && DEAD_CARD_STATES.contains(&cs.state.to_ascii_lowercase().as_str())
    })
}

fn map_pickle_error(err: Error) -> AcpError {
    if let Some(api) = err.api() {
        if api.is_account_suspended() {
            return AcpError::internal(
                "Pickle account is suspended (403 account_suspended). Do not retry; check your account status in the Pickle app.",
            );
        }
        if api.is_cdn_forbidden() {
            return AcpError::internal(
                "Pickle CDN rejected the client build header (CloudFront HTML 403). Run `openpickle-acp doctor` or override PICKLE_APP_BUILD.",
            );
        }
        if api.is_session_not_found() || api.status == 401 || api.status == 403 {
            return AcpError::auth_required(format!(
                "Pickle authentication expired or invalid ({}). Sign in again with `openpickle-acp login`.",
                api.detail.as_deref().unwrap_or("unauthorized")
            ));
        }
    }
    if matches!(err, Error::SignedOut) {
        return AcpError::auth_required(
            "Pickle is not signed in. Use Settings -> Providers -> Sign in, or run `openpickle-acp login`.",
        );
    }
    AcpError::internal(err.to_string())
}

impl AcpAgent for PickleAcpDriver {
    fn info(&self) -> ImplementationInfo {
        ImplementationInfo {
            name: "openpickle-acp".into(),
            title: Some("Pickle (피클)".into()),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }

    fn capabilities(&self) -> Value {
        json!({
            "loadSession": true,
            "promptCapabilities": {
                "image": true,
                "audio": false,
                "embeddedContext": true,
            },
            "sessionCapabilities": {
                "list": {},
            },
            "auth": {
                "logout": {},
            },
        })
    }

    fn auth_methods(&self) -> Vec<Value> {
        vec![
            json!({
                "type": "terminal",
                "id": "pickle-kakao",
                "name": "Kakao OAuth Sign-in",
                "description": "Sign in to Pickle using Kakao OAuth PKCE (supports Omarchy/Linux browser callback).",
                "args": ["login", "--method", "kakao"],
            }),
            json!({
                "type": "terminal",
                "id": "pickle-google",
                "name": "Google Sign-in",
                "description": "Sign in to Pickle with your Google Account via Stytch PKCE OAuth.",
                "args": ["login", "--method", "google"],
            }),
            json!({
                "type": "terminal",
                "id": "pickle-sms",
                "name": "Phone SMS Sign-in",
                "description": "Sign in to Pickle via 6-digit SMS code (keeps your phone and desktop app signed in).",
                "args": ["login", "--method", "sms"],
            }),
            json!({
                "type": "env_var",
                "id": "pickle-token",
                "name": "Pickle Token",
                "description": "Supply PICKLE_SESSION_TOKEN (ls_...) or PICKLE_ACCESS_TOKEN directly.",
                "vars": [
                    { "name": "PICKLE_SESSION_TOKEN", "label": "Login session token (ls_...)" },
                    { "name": "PICKLE_ACCESS_TOKEN", "label": "Access token JWT (optional, 5m)" },
                ],
            }),
        ]
    }

    fn is_authenticated(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.ensure_synced().await.is_ok() })
    }

    fn logout(&self) -> BoxFuture<'_, Result<(), AcpError>> {
        Box::pin(async move {
            let client = {
                let mut st = self.state.lock().await;
                st.rooms.clear();
                st.session_rooms.clear();
                st.session_last_seq.clear();
                st.client.take()
            };
            if let Some(client) = client {
                // Stop all clones and let any in-flight rotation finish before erasing the file.
                client
                    .close_login_session()
                    .await
                    .map_err(map_pickle_error)?;
            }
            self.config
                .store
                .clear()
                .map_err(|err| AcpError::internal(format!("Failed to clear session: {err}")))
        })
    }

    fn create_session(&self, _cwd: String) -> BoxFuture<'_, Result<SessionSetup, AcpError>> {
        Box::pin(async move {
            let (_, rooms) = self.ensure_synced().await?;
            let primary = rooms
                .iter()
                .find(|r| r.kind == "character" && !r.observer)
                .or_else(|| rooms.iter().find(|r| !r.observer))
                .or_else(|| rooms.first())
                .ok_or_else(|| AcpError::internal("No Pickle rooms found for this account."))?;
            let session_id = format!("pickle-session:{}", uuid::Uuid::new_v4());
            {
                let mut st = self.state.lock().await;
                st.session_rooms
                    .insert(session_id.clone(), primary.room_id.clone());
                st.session_last_seq.insert(
                    (session_id.clone(), primary.room_id.clone()),
                    primary.last_seq,
                );
            }
            Ok(SessionSetup {
                session_id,
                config_options: Self::build_config_options(&rooms, &primary.room_id),
                available_commands: Self::available_commands(),
            })
        })
    }

    fn list_sessions(&self, cwd: String) -> BoxFuture<'_, Result<Vec<SessionInfo>, AcpError>> {
        Box::pin(async move {
            let (_, rooms) = self.ensure_synced().await?;
            Ok(rooms
                .iter()
                .map(|r| SessionInfo {
                    session_id: format!("pickle:{}", r.room_id),
                    cwd: cwd.clone(),
                    title: Some(format!("Pickle · {}", Self::room_label(r))),
                    updated_at: (!r.last_event_at.is_empty()).then(|| r.last_event_at.clone()),
                })
                .collect())
        })
    }

    fn load_session(
        &self,
        session_id: String,
        _cwd: String,
        handle: SessionHandle,
    ) -> BoxFuture<'_, Result<SessionSetup, AcpError>> {
        Box::pin(async move {
            let (client, rooms) = self.ensure_synced().await?;
            let active_room_id = self
                .state
                .lock()
                .await
                .session_rooms
                .get(&session_id)
                .cloned();
            let room = if session_id.starts_with("pickle:") {
                Self::listed_room(&session_id, &rooms)
            } else {
                active_room_id
                    .as_deref()
                    .and_then(|room_id| rooms.iter().find(|room| room.room_id == room_id))
            }
            .ok_or_else(|| {
                AcpError::invalid_params("Unknown Pickle session or unavailable room")
            })?;
            let room_id = &room.room_id;
            let history = client
                .get_history(room_id)
                .await
                .map_err(map_pickle_error)?;
            let mut max_seq = room.last_seq.max(history.head_seq);
            let mut messages = history.messages;
            let mut before = messages.iter().map(|item| item.seq).min().unwrap_or(0);
            while before > 1 {
                let page = client
                    .get_history_page(room_id, before, 250)
                    .await
                    .map_err(map_pickle_error)?;
                messages.extend(page.messages);
                if !page.has_more {
                    break;
                }
                if page.next_before <= 0 || page.next_before >= before {
                    return Err(AcpError::internal(
                        "Pickle history pagination did not advance",
                    ));
                }
                before = page.next_before;
            }
            messages.sort_unstable_by_key(|item| item.seq);
            max_seq = max_seq.max(messages.last().map_or(0, |item| item.seq));
            {
                let mut st = self.state.lock().await;
                if st.session_rooms.get(&session_id) != active_room_id.as_ref() {
                    return Err(AcpError::invalid_params(
                        "Pickle session changed while loading",
                    ));
                }
                st.session_rooms.insert(session_id.clone(), room_id.clone());
                st.session_last_seq
                    .insert((session_id.clone(), room_id.clone()), max_seq);
            }

            handle.send_session_info(Some(&Self::room_label(room)), None);
            for item in &messages {
                let body = converter::render_pickle_message(
                    item.text.as_deref().unwrap_or(""),
                    item.app_references.as_ref(),
                );
                let text = match item
                    .reply_to
                    .as_ref()
                    .and_then(converter::format_reply_quote)
                {
                    Some(quote) if !body.is_empty() => format!("{quote}\n\n{body}"),
                    Some(quote) => quote,
                    None => body,
                };
                if item.role == "user" {
                    if !text.is_empty() {
                        handle.send_user_text(&text, Some(&item.id));
                    }
                } else if item.role == "assistant" {
                    if !text.is_empty() {
                        handle.send_text(&text, Some(&item.id));
                    }
                    converter::emit_history_attachments(item, &handle, Some(&item.id));
                }
            }

            let options_rooms = if Self::listed_room(&session_id, &rooms).is_some() {
                std::slice::from_ref(room)
            } else {
                &rooms
            };
            Ok(SessionSetup {
                session_id,
                config_options: Self::build_config_options(options_rooms, room_id),
                available_commands: Self::available_commands(),
            })
        })
    }

    fn set_config_option(
        &self,
        session_id: String,
        config_id: String,
        value: String,
    ) -> BoxFuture<'_, Result<Vec<SessionConfigOption>, AcpError>> {
        Box::pin(async move {
            let mut st = self.state.lock().await;
            let current = st
                .session_rooms
                .get(&session_id)
                .cloned()
                .ok_or_else(|| AcpError::invalid_params("Unknown Pickle session"))?;
            if session_id.starts_with("pickle:") {
                let room = Self::listed_room(&session_id, &st.rooms).ok_or_else(|| {
                    AcpError::invalid_params("Pickle room is no longer available")
                })?;
                if config_id == "model" && value != current {
                    return Err(AcpError::invalid_params(
                        "A listed session is bound to its room",
                    ));
                }
                return Ok(Self::build_config_options(
                    std::slice::from_ref(room),
                    &current,
                ));
            }
            if config_id != "model" {
                return Ok(Self::build_config_options(&st.rooms, &current));
            }
            let seq = st
                .rooms
                .iter()
                .find(|room| room.room_id == value && !room.observer)
                .map(|room| room.last_seq)
                .ok_or_else(|| AcpError::invalid_params("Unknown or read-only Pickle room"))?;
            st.session_rooms.insert(session_id.clone(), value.clone());
            st.session_last_seq
                .entry((session_id, value.clone()))
                .or_insert(seq);
            Ok(Self::build_config_options(&st.rooms, &value))
        })
    }

    fn close_session(&self, session_id: String) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mut st = self.state.lock().await;
            st.session_rooms.remove(&session_id);
            st.session_last_seq.retain(|(sid, _), _| sid != &session_id);
        })
    }

    fn prompt(&self, mut ctx: PromptContext) -> BoxFuture<'_, Result<StopReason, AcpError>> {
        Box::pin(async move {
            let Some(synced) = before_cancel(&mut ctx.cancel, self.ensure_synced()).await else {
                return Ok(StopReason::Cancelled);
            };
            let (client, rooms) = synced?;
            let session_id = ctx.handle.session_id().to_owned();
            let room_id = self
                .state
                .lock()
                .await
                .session_rooms
                .get(&session_id)
                .cloned()
                .ok_or_else(|| AcpError::invalid_params("Unknown Pickle session"))?;
            let room_meta = rooms
                .iter()
                .find(|room| room.room_id == room_id)
                .ok_or_else(|| AcpError::invalid_params("Pickle room is no longer available"))?;
            if *ctx.cancel.borrow() {
                return Ok(StopReason::Cancelled);
            }

            let parsed_prompt = parse_t3_prompt(&ctx.text);
            let user_text = parsed_prompt.text;
            if self
                .handle_slash_command(&client, &room_id, &user_text, &ctx)
                .await?
            {
                return Ok(StopReason::EndTurn);
            }

            if room_meta.observer {
                let label = Self::room_label(room_meta);
                ctx.handle.send_text(
                    &format!(
                        "This Pickle room (**{label}**) is read-only (`observer=true`: your character chatting with a friend's character). Switch the room selector to your main Pickle character room to send messages."
                    ),
                    None,
                );
                return Ok(StopReason::EndTurn);
            }
            let is_primary_character_room = room_meta.kind == "character";

            // Serialize turns targeting the same Pickle room so parallel subagents never
            // cross-contaminate SSE frames, activities, or responder_finished signals.
            let Some(_room_guard) = self.acquire_room_lock(&room_id, &mut ctx).await else {
                return Ok(StopReason::Cancelled);
            };

            let (current_room_seq, prev_session_seq) = {
                let st = self.state.lock().await;
                let latest_room_seq = st
                    .rooms
                    .iter()
                    .find(|r| r.room_id == room_id)
                    .map(|r| r.last_seq)
                    .unwrap_or(0)
                    .max(room_meta.last_seq);
                let prev_seq = st
                    .session_last_seq
                    .get(&(session_id.clone(), room_id.clone()))
                    .copied();
                (latest_room_seq, prev_seq)
            };

            let mut tracker = TurnTracker {
                emitted_by_msg: HashMap::new(),
                pending_partials: HashSet::new(),
                final_messages: HashSet::new(),
                emitted_attachments: HashSet::new(),
                handled_requests: HashSet::new(),
                seen_subagents: HashSet::new(),
                delegated_from: parsed_prompt.delegated_from,
            };
            let mut last_seq = prev_session_seq.unwrap_or(current_room_seq);

            // Catch up any messages that arrived while idle (post-call transcripts, delayed
            // handoff summaries, proactive alerts, or messages from the Pickle mobile app).
            if let Some(prev_seq) = prev_session_seq
                && current_room_seq > prev_seq
            {
                let (caught_up_seq, _) = self
                    .drain_history_delta_once(
                        &client,
                        &room_id,
                        prev_seq,
                        &ctx.handle,
                        &mut ctx.cancel,
                        &mut tracker,
                        true,
                    )
                    .await;
                if !*ctx.cancel.borrow() && caught_up_seq < current_room_seq {
                    return Err(AcpError::internal(
                        "Could not catch up on Pickle room history; message was not sent",
                    ));
                }
                last_seq = last_seq.max(caught_up_seq);
            }
            if *ctx.cancel.borrow() {
                return Ok(StopReason::Cancelled);
            }
            let turn_start_seq = last_seq;
            let mut delta_cursor = turn_start_seq;

            // Upload any inline ACP image attachments first.
            let mut attachments = Vec::new();
            for (idx, img) in ctx.images.iter().enumerate() {
                let bytes = STANDARD.decode(&img.data).map_err(|err| {
                    AcpError::invalid_params(format!("Invalid base64 image: {err}"))
                })?;
                let ext = img.mime_type.split('/').nth(1).unwrap_or("png");
                let filename = format!("image-{}.{ext}", idx + 1);
                let file = AttachmentFile::new(&filename, bytes).map_err(|err| {
                    AcpError::invalid_params(format!("Invalid image attachment: {err}"))
                })?;
                let upload_id = uuid::Uuid::new_v4().to_string();
                let Some(uploaded) =
                    before_cancel(&mut ctx.cancel, client.upload_attachment(&file, &upload_id))
                        .await
                else {
                    return Ok(StopReason::Cancelled);
                };
                let uploaded = uploaded.map_err(map_pickle_error)?;
                if !uploaded.reference.is_empty() {
                    attachments.push(uploaded.reference);
                }
            }

            // Open SSE stream BEFORE sending the message so no early frames are missed.
            let mut sse_stream: Option<
                std::pin::Pin<
                    Box<
                        dyn futures_util::Stream<Item = openpickle_api::Result<PickleEvent>> + Send,
                    >,
                >,
            > = match before_cancel(&mut ctx.cancel, client.events()).await {
                Some(events) => events.ok().map(|s| Box::pin(s) as _),
                None => return Ok(StopReason::Cancelled),
            };

            let Some(sent) = before_cancel(
                &mut ctx.cancel,
                client.send_message(
                    &room_id,
                    &user_text,
                    SendMessageOptions {
                        attachments,
                        ..Default::default()
                    },
                ),
            )
            .await
            else {
                return Ok(StopReason::Cancelled);
            };
            sent.map_err(map_pickle_error)?;

            let mut activity_tool_calls: HashSet<String> = HashSet::new();
            let mut pending_handoffs: HashMap<String, ActiveHandoff> = HashMap::new();
            let mut last_thought_label: Option<String> = None;
            let mut received_final_response = false;
            let mut saw_subagent = false;
            let mut subagent_max_seq: i64 = turn_start_seq;
            let mut post_handoff_assistant_received = false;
            let mut responder_finished = false;
            let mut quiet_deadline: Option<Instant> = None;

            let turn_started_at = Instant::now();
            let base_deadline = turn_started_at + self.config.turn_timeout;
            let handoff_deadline = turn_started_at + self.config.handoff_timeout;
            let mut next_handoff_poll = Instant::now() + self.config.handoff_poll_interval;
            let mut next_delta_poll = Instant::now() + self.config.poll_interval;
            let mut next_sse_reconnect: Option<Instant> = None;

            if sse_stream.is_some() {
                loop {
                    if *ctx.cancel.borrow() {
                        break;
                    }
                    let now = Instant::now();
                    let active_handoffs = pending_handoffs.values().any(|h| !h.finished);
                    let effective_deadline = if active_handoffs {
                        handoff_deadline
                    } else {
                        base_deadline
                    };
                    if now >= effective_deadline {
                        break;
                    }

                    let mut next_wake = effective_deadline;
                    if !active_handoffs
                        && tracker.pending_partials.is_empty()
                        && let Some(q) = quiet_deadline
                        && q < next_wake
                    {
                        next_wake = q;
                    }
                    if active_handoffs && next_handoff_poll < next_wake {
                        next_wake = next_handoff_poll;
                    }
                    if (sse_stream.is_none()
                        || !tracker.pending_partials.is_empty()
                        || (saw_subagent && !active_handoffs && !post_handoff_assistant_received))
                        && next_delta_poll < next_wake
                    {
                        next_wake = next_delta_poll;
                    }
                    if let Some(rc) = next_sse_reconnect
                        && rc < next_wake
                    {
                        next_wake = rc;
                    }
                    let sleep_dur = next_wake.saturating_duration_since(now);

                    let next_sse_fut = async {
                        match sse_stream.as_mut() {
                            Some(s) => Some(s.next().await),
                            None => std::future::pending().await,
                        }
                    };

                    tokio::select! {
                        biased;
                        changed = ctx.cancel.changed() => {
                            if changed.is_ok() && *ctx.cancel.borrow() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep(sleep_dur) => {
                            let now = Instant::now();

                            // Reconnect SSE if it dropped mid-turn or mid-handoff.
                            if let Some(rc) = next_sse_reconnect
                                && now >= rc
                            {
                                next_sse_reconnect = None;
                                match before_cancel(&mut ctx.cancel, client.events()).await {
                                    Some(Ok(s)) => sse_stream = Some(Box::pin(s) as _),
                                    Some(Err(_)) => next_sse_reconnect = Some(now + self.config.poll_interval),
                                    None => break,
                                }
                            }

                            // Poll active handoffs (phone calls, background tasks) for live status & completion.
                            if pending_handoffs.values().any(|h| !h.finished) && now >= next_handoff_poll {
                                let newly_finished = self
                                    .poll_active_handoffs(&client, &mut pending_handoffs, &ctx.handle)
                                    .await;
                                next_handoff_poll = Instant::now() + self.config.handoff_poll_interval;
                                if newly_finished && !pending_handoffs.values().any(|h| !h.finished) {
                                    let (new_seq, got_asst) = self
                                        .drain_history_delta_once(
                                            &client,
                                            &room_id,
                                            delta_cursor,
                                            &ctx.handle,
                                            &mut ctx.cancel,
                                            &mut tracker,
                                            false,
                                        )
                                        .await;
                                    delta_cursor = delta_cursor.max(new_seq);
                                    if new_seq > last_seq {
                                        last_seq = new_seq;
                                    }
                                    if got_asst {
                                        received_final_response = true;
                                        if last_seq > subagent_max_seq {
                                            post_handoff_assistant_received = true;
                                        }
                                    }
                                    let settle = if post_handoff_assistant_received {
                                        self.config.settle_quiet
                                    } else {
                                        self.config.subagent_settle_quiet
                                    };
                                    quiet_deadline = Some(Instant::now() + settle);
                                    next_delta_poll = Instant::now() + self.config.poll_interval;
                                }
                            }

                            // Reconcile incomplete streams and look for post-handoff summaries.
                            let still_active_handoffs = pending_handoffs.values().any(|h| !h.finished);
                            if (sse_stream.is_none()
                                || !tracker.pending_partials.is_empty()
                                || (saw_subagent && !still_active_handoffs && !post_handoff_assistant_received))
                                && now >= next_delta_poll
                            {
                                let (new_seq, got_asst) = self
                                    .drain_history_delta_once(
                                        &client,
                                        &room_id,
                                        delta_cursor,
                                        &ctx.handle,
                                        &mut ctx.cancel,
                                        &mut tracker,
                                        false,
                                    )
                                    .await;
                                if new_seq > delta_cursor {
                                    delta_cursor = new_seq;
                                }
                                if new_seq > last_seq {
                                    last_seq = new_seq;
                                }
                                if got_asst {
                                    received_final_response = true;
                                    if saw_subagent && last_seq > subagent_max_seq {
                                        post_handoff_assistant_received = true;
                                    }
                                    if !still_active_handoffs {
                                        quiet_deadline = Some(Instant::now() + self.config.settle_quiet);
                                    }
                                }
                                next_delta_poll = Instant::now() + self.config.poll_interval;
                            }

                            let still_active_handoffs = pending_handoffs.values().any(|h| !h.finished);
                            if !still_active_handoffs
                                && tracker.pending_partials.is_empty()
                                && let Some(q) = quiet_deadline
                                && Instant::now() >= q
                                && received_final_response
                            {
                                break;
                            }
                            if Instant::now() >= effective_deadline {
                                break;
                            }
                        }
                        maybe_item = next_sse_fut => {
                            let Some(item) = maybe_item else { continue };
                            let ev = match item {
                                Some(Ok(ev)) => ev,
                                None | Some(Err(_)) => {
                                    // Reconcile the persisted response before deciding that a dropped
                                    // stream is complete. Partial text alone never settles the turn.
                                    sse_stream = None;
                                    let still_active = pending_handoffs.values().any(|h| !h.finished);
                                    let (new_seq, got_asst) = self
                                        .drain_history_delta_once(
                                            &client,
                                            &room_id,
                                            delta_cursor,
                                            &ctx.handle,
                                            &mut ctx.cancel,
                                            &mut tracker,
                                            false,
                                        )
                                        .await;
                                    delta_cursor = delta_cursor.max(new_seq);
                                    if new_seq > last_seq {
                                        last_seq = new_seq;
                                    }
                                    if got_asst {
                                        received_final_response = true;
                                        if saw_subagent && last_seq > subagent_max_seq {
                                            post_handoff_assistant_received = true;
                                        }
                                        if !still_active {
                                            quiet_deadline = Some(Instant::now() + self.config.settle_quiet);
                                        }
                                    }
                                    if !still_active && tracker.pending_partials.is_empty() {
                                        if received_final_response
                                            && (responder_finished || !saw_subagent)
                                        {
                                            break;
                                        }
                                        if !saw_subagent && !received_final_response {
                                            // Fall through to poll_history_delta fallback below.
                                            break;
                                        }
                                    }
                                    next_sse_reconnect = Some(Instant::now() + self.config.poll_interval);
                                    next_delta_poll = Instant::now() + self.config.poll_interval;
                                    continue;
                                }
                            };

                            match ev {
                                PickleEvent::Chat(ChatEvent::Activity { state, label, .. })
                                    if is_primary_character_room =>
                                {
                                    let clean_label = label
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty());
                                    if state == "thinking" {
                                        let thought = clean_label.unwrap_or("Thinking...");
                                        if last_thought_label.as_deref() != Some(thought) {
                                            ctx.handle.send_thought(&format!("{thought}\n"));
                                            last_thought_label = Some(thought.to_owned());
                                        }
                                    } else if state == "tool"
                                        && let Some(text_label) = clean_label
                                    {
                                        last_thought_label = None;
                                        let tc_id = format!("pickle-act-{text_label}");
                                        if activity_tool_calls.insert(tc_id.clone()) {
                                            ctx.handle.send_tool_call(
                                                &tc_id,
                                                text_label,
                                                "in_progress",
                                                None,
                                            );
                                        }
                                    }
                                    if received_final_response
                                        && !pending_handoffs.values().any(|h| !h.finished)
                                    {
                                        let q = if saw_subagent && !post_handoff_assistant_received {
                                            self.config.subagent_settle_quiet
                                        } else {
                                            self.config.settle_quiet
                                        };
                                        quiet_deadline = Some(Instant::now() + q);
                                    }
                                }
                                PickleEvent::Chat(ChatEvent::AssistantPartial { id, text, .. })
                                    if is_primary_character_room =>
                                {
                                    if tracker.final_messages.contains(&id) {
                                        continue;
                                    }
                                    last_thought_label = None;
                                    tracker.pending_partials.insert(id.clone());
                                    quiet_deadline = None;
                                    emit_delta_rendered(
                                        &ctx.handle,
                                        &mut tracker.emitted_by_msg,
                                        &id,
                                        converter::render_pickle_message_streaming(&text),
                                        true,
                                    );
                                }
                                PickleEvent::Chat(ChatEvent::Assistant { id, text, seq, .. })
                                    if is_primary_character_room =>
                                {
                                    last_thought_label = None;
                                    last_seq = last_seq.max(seq);
                                    for tc_id in activity_tool_calls.drain() {
                                        ctx.handle.update_tool_call(&tc_id, "completed", None);
                                    }
                                    received_final_response = true;
                                    tracker.final_messages.insert(id.clone());
                                    tracker.pending_partials.remove(&id);
                                    emit_delta_rendered(
                                        &ctx.handle,
                                        &mut tracker.emitted_by_msg,
                                        &id,
                                        converter::render_pickle_message(&text, None),
                                        true,
                                    );
                                    if saw_subagent && seq > subagent_max_seq {
                                        post_handoff_assistant_received = true;
                                        if pending_handoffs.values().any(|h| !h.finished) {
                                            self.poll_active_handoffs(
                                                &client,
                                                &mut pending_handoffs,
                                                &ctx.handle,
                                            )
                                            .await;
                                        }
                                    }
                                    if !pending_handoffs.values().any(|h| !h.finished) {
                                        let q = if saw_subagent && !post_handoff_assistant_received {
                                            self.config.subagent_settle_quiet
                                        } else {
                                            self.config.settle_quiet
                                        };
                                        quiet_deadline = Some(Instant::now() + q);
                                    }
                                }
                                PickleEvent::Chat(ChatEvent::Subagent {
                                    id,
                                    title,
                                    path,
                                    seq,
                                    ..
                                }) if is_primary_character_room => {
                                    last_thought_label = None;
                                    last_seq = last_seq.max(seq);
                                    saw_subagent = true;
                                    subagent_max_seq = subagent_max_seq.max(seq);
                                    post_handoff_assistant_received = false;
                                    let tc_id = format!("pickle-sub-{id}");
                                    tracker.seen_subagents.insert(id.clone());
                                    ctx.handle.send_tool_call(
                                        &tc_id,
                                        &title,
                                        "in_progress",
                                        Some(json!({ "path": path })),
                                    );
                                    let handoff_name = path
                                        .strip_prefix("handoffs/")
                                        .unwrap_or(&path)
                                        .to_owned();
                                    pending_handoffs.insert(
                                        id,
                                        ActiveHandoff {
                                            tc_id,
                                            title,
                                            name: handoff_name,
                                            last_status_text: None,
                                            last_plan: None,
                                            missing_polls: 0,
                                            finished: false,
                                        },
                                    );
                                    // Keep the turn open while the handoff runs instead of settling early.
                                    quiet_deadline = None;
                                    next_handoff_poll =
                                        Instant::now() + self.config.handoff_poll_interval;
                                }
                                PickleEvent::Chat(ChatEvent::AgentRequest {
                                    id,
                                    seq,
                                    state,
                                    request,
                                    ..
                                }) if is_primary_character_room => {
                                    if let Some(s) = seq {
                                        last_seq = last_seq.max(s);
                                    }
                                    let dead = state.as_deref().is_some_and(|s| {
                                        DEAD_CARD_STATES.contains(&s.to_ascii_lowercase().as_str())
                                    });
                                    if !dead
                                        && let Some(req) = request
                                        && tracker.handled_requests.insert(id.clone())
                                    {
                                        self.handle_agent_request(
                                            &client,
                                            &id,
                                            &req,
                                            &ctx.handle,
                                            &mut ctx.cancel,
                                            tracker.delegated_from.as_deref(),
                                        )
                                        .await;
                                        if *ctx.cancel.borrow() {
                                            break;
                                        }
                                        received_final_response = true;
                                        if !pending_handoffs.values().any(|h| !h.finished) {
                                            quiet_deadline =
                                                Some(Instant::now() + self.config.settle_quiet);
                                        }
                                    }
                                }
                                PickleEvent::Chat(ChatEvent::Responder { state })
                                    if is_primary_character_room && state == "chat_turn_finished" =>
                                {
                                    responder_finished = true;
                                    if saw_subagent
                                        && post_handoff_assistant_received
                                        && pending_handoffs.values().any(|h| !h.finished)
                                    {
                                        self.poll_active_handoffs(
                                            &client,
                                            &mut pending_handoffs,
                                            &ctx.handle,
                                        )
                                        .await;
                                    }
                                    let active = pending_handoffs.values().any(|h| !h.finished);
                                    if !active {
                                        if !received_final_response || !tracker.pending_partials.is_empty() {
                                            let (new_seq, got_asst) = self
                                                .drain_history_delta_once(
                                                    &client,
                                                    &room_id,
                                                    delta_cursor,
                                                    &ctx.handle,
                                                    &mut ctx.cancel,
                                                    &mut tracker,
                                                    false,
                                                )
                                                .await;
                                            if new_seq > delta_cursor {
                                                delta_cursor = new_seq;
                                            }
                                            if new_seq > last_seq {
                                                last_seq = new_seq;
                                            }
                                            if got_asst {
                                                received_final_response = true;
                                            }
                                        }
                                        if received_final_response
                                            && tracker.pending_partials.is_empty()
                                            && (!saw_subagent || post_handoff_assistant_received)
                                        {
                                            break;
                                        }
                                        if received_final_response {
                                            quiet_deadline = Some(
                                                Instant::now() + self.config.subagent_settle_quiet,
                                            );
                                        }
                                    }
                                }
                                PickleEvent::Room(room_ev) => {
                                    let RoomEvent::Advanced {
                                        room_id: ev_room_id,
                                        last_seq: ev_seq,
                                        ..
                                    } = *room_ev;
                                    if ev_room_id == room_id && ev_seq > delta_cursor {
                                        let (new_seq, got_asst) = self
                                            .drain_history_delta_once(
                                                &client,
                                                &room_id,
                                                delta_cursor,
                                                &ctx.handle,
                                                &mut ctx.cancel,
                                                &mut tracker,
                                                false,
                                            )
                                            .await;
                                        delta_cursor = delta_cursor.max(new_seq);
                                        last_seq = last_seq.max(new_seq);
                                        if got_asst {
                                            received_final_response = true;
                                            if saw_subagent && last_seq > subagent_max_seq {
                                                post_handoff_assistant_received = true;
                                            }
                                            if !pending_handoffs.values().any(|h| !h.finished) {
                                                quiet_deadline =
                                                    Some(Instant::now() + self.config.settle_quiet);
                                            }
                                        }
                                    }
                                }
                                PickleEvent::Unknown { name, .. }
                                    if is_primary_character_room && name == "chat" =>
                                {
                                    // Unrecognized chat SSE event (e.g. a server-updated agent_request
                                    // payload): drain history/delta from delta_cursor so interactive
                                    // request cards (otp/login/browser/choice) are never dropped.
                                    let (new_seq, got_asst) = self
                                        .drain_history_delta_once(
                                            &client,
                                            &room_id,
                                            delta_cursor,
                                            &ctx.handle,
                                            &mut ctx.cancel,
                                            &mut tracker,
                                            false,
                                        )
                                        .await;
                                    delta_cursor = delta_cursor.max(new_seq);
                                    last_seq = last_seq.max(new_seq);
                                    if got_asst {
                                        received_final_response = true;
                                        if !pending_handoffs.values().any(|h| !h.finished) {
                                            quiet_deadline =
                                                Some(Instant::now() + self.config.settle_quiet);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }

                // Finalize any remaining activity / handoff tool calls on turn exit.
                for tc_id in activity_tool_calls.drain() {
                    ctx.handle.update_tool_call(&tc_id, "completed", None);
                }
                let final_handoff_note = if *ctx.cancel.borrow() {
                    "Stopped waiting for Pickle to confirm the handoff status."
                } else {
                    "Pickle did not confirm handoff completion before the turn ended."
                };
                for h in pending_handoffs.values_mut() {
                    if !h.finished {
                        ctx.handle
                            .update_tool_call(&h.tc_id, "failed", Some(final_handoff_note));
                        h.finished = true;
                    }
                }

                // Always perform one idempotent delta drain from `delta_cursor` before finishing
                // the turn so any `agent_request` (e.g. otp/login/browser cards) or messages stored
                // at seqs before an SSE `Assistant` frame are never skipped.
                if !*ctx.cancel.borrow() && last_seq > delta_cursor {
                    let (new_seq, _) = self
                        .drain_history_delta_once(
                            &client,
                            &room_id,
                            delta_cursor,
                            &ctx.handle,
                            &mut ctx.cancel,
                            &mut tracker,
                            false,
                        )
                        .await;
                    delta_cursor = delta_cursor.max(new_seq);
                }

                // If SSE closed early before any reply or open request arrived, fall back to history/delta.
                if !received_final_response && !responder_finished && !*ctx.cancel.borrow() {
                    delta_cursor = self
                        .poll_history_delta(
                            &client,
                            &room_id,
                            delta_cursor,
                            &mut ctx,
                            &mut tracker,
                            base_deadline.min(Instant::now() + Duration::from_secs(45)),
                        )
                        .await;
                }
            } else {
                delta_cursor = self
                    .poll_history_delta(
                        &client,
                        &room_id,
                        last_seq,
                        &mut ctx,
                        &mut tracker,
                        base_deadline.min(Instant::now() + Duration::from_secs(45)),
                    )
                    .await;
            }

            {
                let mut st = self.state.lock().await;
                let entry = st
                    .session_last_seq
                    .entry((session_id, room_id.clone()))
                    .or_insert(delta_cursor);
                *entry = (*entry).max(delta_cursor);
                if let Some(room) = st.rooms.iter_mut().find(|r| r.room_id == room_id) {
                    room.last_seq = room.last_seq.max(delta_cursor);
                }
            }
            if delta_cursor > turn_start_seq && !*ctx.cancel.borrow() {
                let _ = client.mark_read(&room_id, delta_cursor).await;
            }

            if *ctx.cancel.borrow() {
                Ok(StopReason::Cancelled)
            } else if !tracker.pending_partials.is_empty() {
                Err(AcpError::internal(
                    "Pickle timed out before finishing its streamed reply",
                ))
            } else {
                Ok(StopReason::EndTurn)
            }
        })
    }
}

async fn before_cancel<T>(
    cancel: &mut watch::Receiver<bool>,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = cancel.wait_for(|cancelled| *cancelled) => None,
        output = work => Some(output),
    }
}

fn emit_delta_rendered(
    handle: &SessionHandle,
    emitted: &mut HashMap<String, String>,
    msg_id: &str,
    formatted: String,
    allow_full_reemit: bool,
) {
    if formatted.is_empty() {
        return;
    }
    let prev = emitted.get(msg_id).cloned().unwrap_or_default();
    if formatted == prev {
        return;
    }
    if let Some(delta) = formatted.strip_prefix(&prev) {
        if !delta.is_empty() {
            handle.send_text(delta, Some(msg_id));
        }
    } else if prev.is_empty() {
        handle.send_text(&formatted, Some(msg_id));
    } else if allow_full_reemit {
        handle.send_text(&format!("\n\n{formatted}"), Some(msg_id));
    } else {
        // Already emitted via SSE; avoid duplicating the full message when history/delta
        // resolves an `app_references` label or quote differently.
        return;
    }
    emitted.insert(msg_id.to_owned(), formatted);
}

fn is_handoff_terminal(state: &str) -> bool {
    TERMINAL_HANDOFF_STATES.contains(&state.trim().to_ascii_lowercase().as_str())
}

fn is_handoff_failed(state: &str) -> bool {
    FAILED_HANDOFF_STATES.contains(&state.trim().to_ascii_lowercase().as_str())
}

fn format_handoff_status(
    state: &str,
    phone_status: Option<&str>,
    latest_log: Option<&str>,
    result_text: Option<&str>,
    subtitle: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    let st = state.trim();
    if !st.is_empty() {
        parts.push(format!("[{st}]"));
    }
    for piece in [phone_status, latest_log, result_text, subtitle]
        .into_iter()
        .flatten()
    {
        let p = clean_pickle_text(piece);
        if !p.is_empty() && !parts.iter().any(|existing| existing == &p) {
            parts.push(p);
        }
    }
    parts.join(" ")
}

impl PickleAcpDriver {
    async fn poll_active_handoffs(
        &self,
        client: &PickleClient,
        pending: &mut HashMap<String, ActiveHandoff>,
        handle: &SessionHandle,
    ) -> bool {
        let mut any_newly_finished = false;
        let handoffs_screen = client.get_handoffs().await.ok();

        for h in pending.values_mut().filter(|h| !h.finished) {
            let list_item: Option<&HandoffItem> = handoffs_screen.as_ref().and_then(|s| {
                s.active_items
                    .iter()
                    .chain(s.recent_items.iter())
                    .chain(s.items.iter())
                    .find(|it| it.name == h.name || it.title == h.title)
            });

            let detail = client.get_handoff(&h.name).await.ok();
            let resolved_state = detail
                .as_ref()
                .map(|d| d.state.as_str())
                .or_else(|| list_item.map(|it| it.state.as_str()));

            let Some(state) = resolved_state else {
                h.missing_polls = h.missing_polls.saturating_add(1);
                if h.missing_polls >= 3 {
                    h.finished = true;
                    any_newly_finished = true;
                    handle.update_tool_call(
                        &h.tc_id,
                        "failed",
                        Some("Pickle could not verify the handoff status."),
                    );
                }
                continue;
            };

            h.missing_polls = 0;

            if let Some(screen) = detail.as_ref() {
                let plan = converter::handoff_to_plan_entries(screen);
                if !plan.is_empty() && h.last_plan.as_ref() != Some(&plan) {
                    handle.send_plan(&plan);
                    h.last_plan = Some(plan);
                }
            }

            let phone_transcript = match list_item.and_then(|it| it.phone_call_id.as_deref()) {
                Some(call_id) if !call_id.is_empty() => client
                    .get_phone_call(call_id)
                    .await
                    .ok()
                    .map(|call| converter::format_phone_call_transcript(&call)),
                _ => None,
            };

            let status_text = phone_transcript.unwrap_or_else(|| {
                format_handoff_status(
                    state,
                    list_item.and_then(|it| it.phone_status_text.as_deref()),
                    detail
                        .as_ref()
                        .and_then(|d| d.latest_log_text.as_deref())
                        .or_else(|| list_item.and_then(|it| it.latest_log_text.as_deref())),
                    list_item.and_then(|it| it.result_text.as_deref()),
                    list_item.and_then(|it| it.subtitle.as_deref()),
                )
            });

            if is_handoff_terminal(state) {
                h.finished = true;
                any_newly_finished = true;
                let tool_status = if is_handoff_failed(state) {
                    "failed"
                } else {
                    "completed"
                };
                let out = (!status_text.is_empty()).then_some(status_text.as_str());
                handle.update_tool_call_rich(&h.tc_id, tool_status, None, out, None);
                if !status_text.is_empty() {
                    h.last_status_text = Some(status_text);
                }
            } else if !status_text.is_empty()
                && h.last_status_text.as_deref() != Some(status_text.as_str())
            {
                handle.update_tool_call_rich(
                    &h.tc_id,
                    "in_progress",
                    None,
                    Some(&status_text),
                    None,
                );
                h.last_status_text = Some(status_text);
            }
        }

        any_newly_finished
    }

    #[allow(clippy::too_many_arguments)]
    async fn drain_history_delta_once(
        &self,
        client: &PickleClient,
        room_id: &str,
        mut cursor: i64,
        handle: &SessionHandle,
        cancel: &mut watch::Receiver<bool>,
        tracker: &mut TurnTracker,
        emit_subagents_completed: bool,
    ) -> (i64, bool) {
        let mut found_final_response = false;
        loop {
            let previous_cursor = cursor;
            let Some(Ok(delta)) =
                before_cancel(cancel, client.get_history_delta(room_id, cursor, Some(100))).await
            else {
                break;
            };
            for item in &delta.items {
                if *cancel.borrow() {
                    return (cursor, found_final_response);
                }
                if item.role == "assistant" {
                    let was_partial = tracker.pending_partials.remove(&item.id);
                    tracker.final_messages.insert(item.id.clone());
                    found_final_response = true;
                    let already_seen = tracker.emitted_by_msg.contains_key(&item.id);
                    if let Some(raw) = item.text.as_deref() {
                        let rendered =
                            converter::render_pickle_message(raw, item.app_references.as_ref());
                        let formatted = if !already_seen {
                            match item
                                .reply_to
                                .as_ref()
                                .and_then(converter::format_reply_quote)
                            {
                                Some(quote) if !rendered.is_empty() => {
                                    format!("{quote}\n\n{rendered}")
                                }
                                Some(quote) => quote,
                                None => rendered,
                            }
                        } else {
                            rendered
                        };
                        emit_delta_rendered(
                            handle,
                            &mut tracker.emitted_by_msg,
                            &item.id,
                            formatted,
                            !already_seen || was_partial,
                        );
                    }
                    if !tracker.emitted_attachments.contains(&item.id)
                        && converter::emit_history_attachments(item, handle, Some(&item.id)) > 0
                    {
                        tracker.emitted_attachments.insert(item.id.clone());
                    }
                } else if item.role == "subagent"
                    && emit_subagents_completed
                    && tracker.seen_subagents.insert(item.id.clone())
                {
                    let title = item.title.as_deref().unwrap_or("Pickle Task");
                    let tc_id = format!("pickle-sub-{}", item.id);
                    handle.send_tool_call(
                        &tc_id,
                        title,
                        "completed",
                        item.path.as_deref().map(|p| json!({ "path": p })),
                    );
                } else if item.role == "agent_request"
                    && !is_card_dead(item, &delta.card_states)
                    && let Some(req) = &item.request
                    && tracker.handled_requests.insert(item.id.clone())
                {
                    self.handle_agent_request(
                        client,
                        &item.id,
                        req,
                        handle,
                        cancel,
                        tracker.delegated_from.as_deref(),
                    )
                    .await;
                    found_final_response = true;
                    if *cancel.borrow() {
                        return (cursor, found_final_response);
                    }
                }
                cursor = cursor.max(item.seq);
            }
            if delta.next_after > cursor {
                cursor = delta.next_after;
            }
            if !delta.has_more || cursor <= previous_cursor {
                break;
            }
        }
        (cursor, found_final_response)
    }

    #[allow(clippy::too_many_arguments)]
    async fn poll_history_delta(
        &self,
        client: &PickleClient,
        room_id: &str,
        mut cursor: i64,
        ctx: &mut PromptContext,
        tracker: &mut TurnTracker,
        deadline: Instant,
    ) -> i64 {
        while !*ctx.cancel.borrow() && Instant::now() < deadline {
            let (new_cursor, got_asst) = self
                .drain_history_delta_once(
                    client,
                    room_id,
                    cursor,
                    &ctx.handle,
                    &mut ctx.cancel,
                    tracker,
                    false,
                )
                .await;
            cursor = cursor.max(new_cursor);
            if got_asst {
                break;
            }
            tokio::select! {
                _ = ctx.cancel.changed() => {
                    if *ctx.cancel.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(self.config.poll_interval) => {}
            }
        }
        cursor
    }
}
