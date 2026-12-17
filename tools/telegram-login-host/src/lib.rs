// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! HTTP adapter for the Telegram text client's AIS login: login start and the
//! sender's confirmation behind workload authentication, and the public AIS
//! browser callback between them. Only the workload middleware can insert the
//! authenticated, login-scoped bot principal into request extensions.
//!
//! One Core and one product database serve the Mini App, the browser and the
//! chat: a confirmed chat session lives beside their sessions and follows the
//! same Single Active Client rules.

mod authority;
mod walk;

pub use authority::{Authority, ISSUER};

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::{
        HeaderValue, StatusCode,
        header::{CACHE_CONTROL, RETRY_AFTER},
    },
    response::{IntoResponse as _, Response},
    routing::{get, post},
};
use nilxone_api::{
    activation::ActivationRefusal,
    bot_admin::{
        ACK_PATH as ADMIN_ACK_PATH, AdminDecisionRequest, AdminDeliveryAck, AdminDeliveryPull,
        DECIDE_PATH as ADMIN_DECIDE_PATH, PULL_PATH as ADMIN_PULL_PATH,
    },
    bot_login::{
        CHAT_ACTIVATION_ANSWER_PATH, CHAT_ACTIVATION_PATH, CHAT_AVATAR_PATH, CHAT_LOCATION_PATH,
        CHAT_PROFILE_PATH, CONFIRM_PATH, ChatActivationAnswer, ChatActivationQuery, ChatAvaia,
        ChatAvaiaLocation, ChatAvaiaProfile, ChatAvatarChoice, ChatAvatarRefusal,
        ChatLocationReport, ChatProfileQuery, ChatProfileSection, GATEWAY_HEALTH_PATH,
        LoginConfirmRefusal, LoginConfirmRequest, LoginConfirmResponse, LoginStartRefusal,
        LoginStartRequest, START_PATH,
    },
    bot_notifications::{
        ACK_PATH as NOTIFICATIONS_ACK_PATH, NotificationAck, NotificationPull,
        NotificationPullRequest, PULL_PATH as NOTIFICATIONS_PULL_PATH,
    },
    bot_speech::{
        ACK_PATH as SPEECH_ACK_PATH, PULL_PATH as SPEECH_PULL_PATH, SpeechAck, SpeechPull,
    },
};
use nilxone_identity::{
    aiaiaiai_sign_in::SignInClient,
    public_info::{
        ActivationError, ChatAvatarOutcome, LegacyBondMigrationRepository, PublicInfoRepository,
        TelegramLoginError, TelegramLoginProgress,
    },
    rate_limit::AttemptLimiter,
};
use serde::{Deserialize, Serialize};

/// The AIS redirect for chat sign-in, registered for client `0x1`.
pub const CALLBACK_PATH: &str = "/api/v1/telegram/login/callback";

/// Where the callback page asks how its sign-in stands, with the state it
/// was given. Public like the callback; it reads and grants nothing.
pub const PROGRESS_PATH: &str = "/api/v1/telegram/login/progress";

/// Trusted middleware supplies the verified bot workload subject after checking
/// its login-start permission. Never deserialize this value from the wire.
#[derive(Clone)]
struct AuthorizedLoginBot(String);

/// What the host needs to finish a chat sign-in after login start.
pub struct ChatSignIn {
    /// Gives a first-time owner their Bond, as browser sign-in does.
    pub provisioning: Option<LegacyBondMigrationRepository>,
    /// The chat session lifetime; the same as a browser product session.
    pub session_ttl_seconds: u64,
}

#[derive(Clone)]
struct LoginHost {
    repository: PublicInfoRepository,
    client: SignInClient,
    /// Public workload verification, separate from AIS provider evidence.
    authority: Authority,
    chat: Option<Arc<ChatSignIn>>,
    /// Per-process only; each replica has its own budget.
    attempts: AttemptLimiter,
}

/// Login start, and with `chat` the callback and confirmation too. Without
/// `chat` the host only starts logins, as before.
pub fn authenticated_router(
    repository: PublicInfoRepository,
    client: SignInClient,
    authority: Authority,
    chat: Option<ChatSignIn>,
) -> Router {
    let host = LoginHost {
        repository,
        client,
        authority: authority.clone(),
        chat: chat.map(Arc::new),
        attempts: AttemptLimiter::default(),
    };
    let callback = host.chat.is_some().then(|| public_router(host.clone()));
    let authenticated = router(host).route_layer(axum::middleware::from_fn_with_state(
        authority,
        authority::authenticate,
    ));
    match callback {
        Some(callback) => authenticated.merge(callback),
        None => authenticated,
    }
}

fn router(host: LoginHost) -> Router {
    let confirm = host.chat.is_some();
    let router = Router::new()
        .route(START_PATH, post(start))
        .route(GATEWAY_HEALTH_PATH, post(gateway_health));
    let router = if confirm {
        router
            .route(CONFIRM_PATH, post(confirm_login))
            .route(CHAT_PROFILE_PATH, post(chat_profile))
            .route(CHAT_LOCATION_PATH, post(chat_location))
            .route(CHAT_AVATAR_PATH, post(chat_avatar))
            .route(walk::PATH, post(walk::control))
            .route(CHAT_ACTIVATION_PATH, post(chat_activation))
            .route(CHAT_ACTIVATION_ANSWER_PATH, post(chat_activation_answer))
            .route(NOTIFICATIONS_PULL_PATH, post(pull_notifications))
            .route(NOTIFICATIONS_ACK_PATH, post(acknowledge_notifications))
            .route(ADMIN_PULL_PATH, post(pull_admin_deliveries))
            .route(ADMIN_ACK_PATH, post(acknowledge_admin_delivery))
            .route(ADMIN_DECIDE_PATH, post(decide_admin_request))
            .route(SPEECH_PULL_PATH, post(pull_speech))
            .route(SPEECH_ACK_PATH, post(acknowledge_speech))
    } else {
        router
    };
    router.with_state(host)
}

/// Read-only probe behind the same workload middleware as product commands.
/// It proves the deployed Bot and Core agree on the signing authority.
/// Deliberately no database access or shared command rate-limit consumption:
/// the signed, body-bounded probe has no product side effect.
async fn gateway_health(principal: Option<Extension<AuthorizedLoginBot>>) -> Response {
    if principal.is_none() {
        return refusal(LoginStartRefusal::ServiceAuthenticationRequired);
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The browser reaches this route from AIS, never with workload credentials.
fn public_router(host: LoginHost) -> Router {
    Router::new()
        .route(CALLBACK_PATH, get(callback))
        .route(PROGRESS_PATH, get(progress))
        .with_state(host)
}

fn now_unix_seconds() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

fn no_store_json(status: StatusCode, body: impl Serialize) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn no_store_error(status: StatusCode, code: &str, message: &str) -> Response {
    no_store_json(
        status,
        serde_json::json!({"error": {"code": code, "message": message}}),
    )
}

fn refusal(reason: LoginStartRefusal) -> Response {
    no_store_error(
        StatusCode::from_u16(reason.http_status()).expect("Core HTTP status"),
        reason.code(),
        "Telegram login could not be started.",
    )
}

fn confirm_refusal(reason: LoginConfirmRefusal) -> Response {
    no_store_error(
        StatusCode::from_u16(reason.http_status()).expect("Core HTTP status"),
        reason.code(),
        "Telegram login could not be confirmed.",
    )
}

fn rate_limited(mut response: Response, retry: u64) -> Response {
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from(retry));
    response
}

fn map_start_error(error: TelegramLoginError) -> Response {
    match &error {
        TelegramLoginError::InvalidInput => {
            tracing::error!(%error, "Telegram login start rejected invalid input");
            refusal(LoginStartRefusal::InvalidProviderEvidence)
        }
        TelegramLoginError::WrongClient
        | TelegramLoginError::SignIn(_)
        | TelegramLoginError::Storage(_)
        | TelegramLoginError::InvalidTransaction(_) => {
            tracing::error!(%error, "Telegram login start failed");
            refusal(LoginStartRefusal::LoginServiceUnavailable)
        }
    }
}

async fn start(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(request): Json<LoginStartRequest>,
) -> Response {
    let Some(Extension(AuthorizedLoginBot(subject))) = principal else {
        return refusal(LoginStartRefusal::ServiceAuthenticationRequired);
    };
    if let Err(reason) = request.validate() {
        return refusal(reason);
    }
    if i64::try_from(request.provider_actor_id).ok() != Some(request.chat_id) {
        return refusal(LoginStartRefusal::InvalidProviderEvidence);
    }
    let Some(now) = now_unix_seconds() else {
        return refusal(LoginStartRefusal::LoginServiceUnavailable);
    };
    // Bucket per Telegram actor so one chatter cannot exhaust the shared bot.
    let limit_key = format!("{subject}:{}", request.provider_actor_id);
    if let Err(retry) = host.attempts.consume(limit_key, now, 30, 60) {
        return rate_limited(refusal(LoginStartRefusal::LoginRateLimited), retry);
    }
    match host
        .repository
        .start_telegram_login(&host.client, &subject, &request, now)
        .await
    {
        Ok(Some(started)) => no_store_json(StatusCode::OK, started),
        // Consumed or expired updates; Core has no distinct login_expired yet.
        Ok(None) => refusal(LoginStartRefusal::InvalidProviderEvidence),
        Err(error) => map_start_error(error),
    }
}

#[derive(Deserialize)]
struct CallbackQuery {
    state: Option<String>,
    code: Option<String>,
    /// An OAuth error response from AIS (RFC 6749 §4.1.2.1).
    error: Option<String>,
}

/// An issuer error code fit for a log line: the registered OAuth grammar,
/// so a crafted callback cannot write arbitrary text into the logs.
fn loggable_error_code(code: &str) -> &str {
    if (1..=64).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
        code
    } else {
        "unrecognized"
    }
}

/// Hand presentation back to the configured AIS. The one-time code stays
/// here, and nothing on the redirect says how the sign-in went: AIS reads the
/// stage from the progress endpoint. The state rides in the fragment only when
/// progress can answer for it, that is once this callback has recorded an
/// outcome for it; a refusal before that sends none and AIS shows a failure.
fn result_redirect(host: &LoginHost, state: Option<&str>) -> Response {
    let config = host.client.config();
    let Ok(mut target) = url::Url::parse(config.issuer()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    target.set_path("/0x1/telegram/result");
    target.set_query(None);
    target
        .query_pairs_mut()
        .append_pair("client_id", config.client_id());
    let fragment = state.map_or_else(String::new, |state| {
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("state", state)
            .finish()
    });
    target.set_fragment(Some(&fragment));
    let mut response = axum::response::Redirect::to(target.as_str()).into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

fn refused(host: &LoginHost, reason: &'static str) -> Response {
    tracing::warn!(reason, "Telegram login callback refused");
    result_redirect(host, None)
}

async fn callback(State(host): State<LoginHost>, Query(query): Query<CallbackQuery>) -> Response {
    if host.chat.is_none() {
        return refused(&host, "chat_sign_in_disabled");
    }
    // The runtime readiness probe calls the bare endpoint without an AIS response.
    if query.state.is_none() && query.code.is_none() && query.error.is_none() {
        return no_store_error(
            StatusCode::BAD_REQUEST,
            "invalid_callback",
            "Sign-in failed",
        );
    }
    // AIS refused the authorization request itself; the person never saw
    // a sign-in page. Only the error code is logged, never state or code.
    if let Some(error) = query.error.as_deref() {
        tracing::warn!(
            reason = "issuer_error",
            error = loggable_error_code(error),
            "Telegram login callback refused"
        );
        // Tell the bot this /login failed, so the chat says so at once.
        if let (Some(state), Some(now)) = (query.state.as_deref(), now_unix_seconds())
            && let Err(error) = host
                .repository
                .refuse_telegram_login(&host.client, state, now)
                .await
        {
            tracing::error!(%error, "recording a refused Telegram login failed");
        }
        // The refusal is recorded for a well-formed state, so progress says `failed`.
        let state = query.state.as_deref().filter(|state| state.len() == 32);
        return result_redirect(&host, state);
    }
    let (Some(state), Some(code)) = (query.state, query.code) else {
        return refused(&host, "missing_state_or_code");
    };
    // Core checks the state first; this only keeps a malformed request from
    // costing a code exchange.
    if state.len() != 32 || code.is_empty() || code.len() > 512 {
        return refused(&host, "malformed_callback");
    }
    let Some(now) = now_unix_seconds() else {
        return refused(&host, "clock_unavailable");
    };
    if host
        .attempts
        .consume("telegram-callback".to_owned(), now, 60, 60)
        .is_err()
    {
        return refused(&host, "rate_limited");
    }
    match host
        .repository
        .verify_telegram_login_callback_with_proof(
            &host.client,
            &state,
            &code,
            Some(host.authority.init_data_proof()),
        )
        .await
    {
        Ok(Some(_)) => {
            tracing::info!("Telegram login callback verified; awaiting the bot");
            result_redirect(&host, Some(&state))
        }
        // Core logged the reason and recorded the failure where it knew the login.
        Ok(None) => result_redirect(&host, Some(&state)),
        Err(error) => {
            tracing::error!(%error, "Telegram login callback failed");
            result_redirect(&host, Some(&state))
        }
    }
}

#[derive(Deserialize)]
struct ProgressQuery {
    state: Option<String>,
}

/// The page's view of its sign-in: one stage word, and while the chat waits
/// for the active client, that client's label. No account, no session.
#[derive(Serialize)]
struct ProgressView {
    stage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_client: Option<String>,
}

async fn progress(State(host): State<LoginHost>, Query(query): Query<ProgressQuery>) -> Response {
    // An origin, not the configured issuer string: a trailing slash or a path
    // there would make every browser reject the response.
    let issuer = url::Url::parse(host.client.config().issuer())
        .ok()
        .map(|issuer| issuer.origin().ascii_serialization())
        .and_then(|origin| HeaderValue::from_str(&origin).ok());
    let mut response = read_progress(host, query).await;
    if let Some(issuer) = issuer {
        response
            .headers_mut()
            .insert("access-control-allow-origin", issuer);
    }
    response
}

async fn read_progress(host: LoginHost, query: ProgressQuery) -> Response {
    let not_found = || {
        no_store_error(
            StatusCode::NOT_FOUND,
            "login_not_found",
            "No such Telegram login.",
        )
    };
    if host.chat.is_none() {
        return not_found();
    }
    let Some(state) = query.state.filter(|state| state.len() == 32) else {
        return not_found();
    };
    let Some(now) = now_unix_seconds() else {
        return no_store_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "login_service_unavailable",
            "Telegram login progress is unavailable.",
        );
    };
    // A page asks about once a second; this bounds a guessing caller.
    if let Err(retry) = host
        .attempts
        .consume("telegram-progress".to_owned(), now, 600, 60)
    {
        return rate_limited(
            no_store_error(
                StatusCode::TOO_MANY_REQUESTS,
                "login_rate_limited",
                "Too many requests.",
            ),
            retry,
        );
    }
    let progress = match host.repository.telegram_login_progress(&state, now).await {
        Ok(Some(progress)) => progress,
        Ok(None) => return not_found(),
        Err(error) => {
            tracing::error!(%error, "reading Telegram login progress failed");
            return no_store_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "login_service_unavailable",
                "Telegram login progress is unavailable.",
            );
        }
    };
    let (stage, active_client) = match progress {
        TelegramLoginProgress::Waiting => ("waiting", None),
        TelegramLoginProgress::AwaitingApproval {
            active_client_label,
        } => ("awaiting_approval", Some(active_client_label)),
        TelegramLoginProgress::SignedIn => ("signed_in", None),
        TelegramLoginProgress::Declined => ("declined", None),
        TelegramLoginProgress::Failed => ("failed", None),
    };
    no_store_json(
        StatusCode::OK,
        ProgressView {
            stage,
            active_client,
        },
    )
}

fn activation_refusal(refusal: ActivationRefusal) -> Response {
    no_store_error(
        StatusCode::from_u16(refusal.http_status()).expect("Core HTTP status"),
        refusal.code(),
        "The chat's activation step was refused.",
    )
}

/// The bot's view of the chat's activation, or why there is none.
fn chat_activation_answer_of(
    answer: Result<Option<nilxone_api::activation::ActivationState>, ActivationError>,
) -> Response {
    match answer {
        Ok(Some(state)) => no_store_json(StatusCode::OK, state),
        Ok(None) => activation_refusal(ActivationRefusal::AuthenticationRequired),
        Err(ActivationError::Refused(refusal)) => activation_refusal(refusal),
        Err(ActivationError::Storage(error)) => {
            tracing::error!(%error, "Telegram chat activation failed");
            no_store_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "login_service_unavailable",
                "The chat's activation is unavailable.",
            )
        }
    }
}

/// The checks protected chat routes share: the authenticated bot,
/// a well-formed sender and chat, and the sender's own budget.
fn verified_chat_caller(
    host: &LoginHost,
    principal: Option<Extension<AuthorizedLoginBot>>,
    chat: &ChatActivationQuery,
    bucket: &str,
) -> Result<(String, u64), Box<Response>> {
    let Some(Extension(AuthorizedLoginBot(subject))) = principal else {
        return Err(Box::new(refusal(
            LoginStartRefusal::ServiceAuthenticationRequired,
        )));
    };
    if host.chat.is_none() {
        return Err(Box::new(refusal(
            LoginStartRefusal::LoginServiceUnavailable,
        )));
    }
    if !chat.is_valid() {
        return Err(Box::new(refusal(
            LoginStartRefusal::InvalidProviderEvidence,
        )));
    }
    let Some(now) = now_unix_seconds() else {
        return Err(Box::new(refusal(
            LoginStartRefusal::LoginServiceUnavailable,
        )));
    };
    let limit_key = format!("{bucket}:{subject}:{}", chat.provider_actor_id);
    if let Err(retry) = host.attempts.consume(limit_key, now, 60, 60) {
        return Err(Box::new(rate_limited(
            refusal(LoginStartRefusal::LoginRateLimited),
            retry,
        )));
    }
    Ok((subject, now))
}

async fn chat_location(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(report): Json<ChatLocationReport>,
) -> Response {
    let (subject, now) = match verified_chat_caller(&host, principal, &report.chat, "location") {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    let Ok(coordinate) =
        nilxone_identity::GeoCoordinate::from_degrees(report.longitude, report.latitude)
    else {
        return no_store_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_location",
            "Invalid location.",
        );
    };
    match host
        .repository
        .record_chat_live_location(
            &subject,
            report.chat.provider_actor_id,
            coordinate,
            report.observed_at,
            now,
        )
        .await
    {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => no_store_error(
            StatusCode::CONFLICT,
            "location_not_applied",
            "The location was not applied.",
        ),
        Err(error) => {
            // The error carries no bound values: neither the coordinate nor
            // the request reaches the log.
            tracing::error!(%error, "Telegram Bond location write failed");
            no_store_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "location_unavailable",
                "The location service is unavailable.",
            )
        }
    }
}

fn avatar_refusal(reason: ChatAvatarRefusal, message: &str) -> Response {
    no_store_error(
        StatusCode::from_u16(reason.http_status()).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        reason.code(),
        message,
    )
}

async fn chat_avatar(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(choice): Json<ChatAvatarChoice>,
) -> Response {
    let (subject, now) = match verified_chat_caller(&host, principal, &choice.chat, "avatar") {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    match host
        .repository
        .set_chat_avatar_model(
            &subject,
            choice.chat.provider_actor_id,
            &choice.action_id,
            choice.body,
            &choice.model,
            now,
        )
        .await
    {
        Ok(ChatAvatarOutcome::Stored) => StatusCode::NO_CONTENT.into_response(),
        Ok(ChatAvatarOutcome::SignInRequired) => avatar_refusal(
            ChatAvatarRefusal::AuthenticationRequired,
            "Sign in from this chat.",
        ),
        Ok(ChatAvatarOutcome::Inactive) => avatar_refusal(
            ChatAvatarRefusal::ChatInactive,
            "Another client of this Bond is active.",
        ),
        Ok(ChatAvatarOutcome::AvaiaUnavailable) => avatar_refusal(
            ChatAvatarRefusal::AvaiaUnavailable,
            "Create the Avaia before choosing its chassis.",
        ),
        Ok(ChatAvatarOutcome::UnknownModel) => avatar_refusal(
            ChatAvatarRefusal::UnknownAvatarModel,
            "That model is not published for this body.",
        ),
        Ok(ChatAvatarOutcome::InvalidActionId) => avatar_refusal(
            ChatAvatarRefusal::InvalidActionId,
            "The action id is not 32 lowercase hexadecimal characters.",
        ),
        Ok(ChatAvatarOutcome::ActionIdReused) => avatar_refusal(
            ChatAvatarRefusal::ActionIdReused,
            "That action id already named another action.",
        ),
        Ok(ChatAvatarOutcome::ActivationFrozen) => avatar_refusal(
            ChatAvatarRefusal::ActivationFrozen,
            "A handoff between clients is under way.",
        ),
        Err(error) => {
            tracing::error!(%error, "Telegram avatar model write failed");
            avatar_refusal(
                ChatAvatarRefusal::AvatarUnavailable,
                "The 3D model could not be stored.",
            )
        }
    }
}

async fn chat_profile(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(query): Json<ChatProfileQuery>,
) -> Response {
    let section = query.section;
    let query = query.chat();
    let (subject, now) = match verified_chat_caller(&host, principal, &query, "chat") {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    match host
        .repository
        .restore_telegram_chat_session(&subject, query.provider_actor_id, now)
        .await
    {
        Ok(Some(owner)) if section == ChatProfileSection::Bond => {
            let avatar_model = match host.repository.read_chat_bond_state(&owner, now).await {
                Ok(state) => state.and_then(|state| state.avatar_model),
                Err(error) => {
                    tracing::error!(%error, "reading Telegram Bond state failed");
                    return no_store_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "profile_unavailable",
                        "The Bond profile is unavailable.",
                    );
                }
            };
            let profile = owner.public_profile();
            let mut body = serde_json::json!({
                "pub_dress": profile.pub_dress,
                "experience": profile.experience,
            });
            if let Some(model) = avatar_model {
                body["avatar_model"] = serde_json::Value::String(model);
            }
            no_store_json(StatusCode::OK, body)
        }
        Ok(Some(owner)) if section == ChatProfileSection::Subscription => {
            match host.repository.read_chat_subscription(&owner, now).await {
                Ok(subscription) => no_store_json(StatusCode::OK, subscription),
                Err(error) => {
                    tracing::error!(%error, "reading Telegram subscription failed");
                    no_store_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "profile_unavailable",
                        "The subscription is unavailable.",
                    )
                }
            }
        }
        Ok(Some(owner)) if section == ChatProfileSection::Memberships => {
            match host.repository.read_chat_memberships(&owner, now).await {
                Ok(memberships) => no_store_json(StatusCode::OK, memberships),
                Err(error) => {
                    tracing::error!(%error, "reading Telegram memberships failed");
                    no_store_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "profile_unavailable",
                        "The memberships are unavailable.",
                    )
                }
            }
        }
        Ok(Some(owner)) if section == ChatProfileSection::Wallet => {
            match host.repository.read_chat_wallet(&owner, now).await {
                Ok(wallet) => no_store_json(StatusCode::OK, wallet),
                Err(error) => {
                    tracing::error!(%error, "reading Telegram Seeds history failed");
                    no_store_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "profile_unavailable",
                        "The Seeds wallet is unavailable.",
                    )
                }
            }
        }
        Ok(Some(owner)) => match host.repository.read_chat_bond_state(&owner, now).await {
            Ok(state) => no_store_json(
                StatusCode::OK,
                ChatAvaiaProfile {
                    avaia: state.and_then(|state| state.avaia).map(|avaia| ChatAvaia {
                        pub_dress: avaia.pub_dress,
                        configured: avaia.configured,
                        location: avaia.location_e7.map(|(latitude_e7, longitude_e7)| {
                            ChatAvaiaLocation {
                                latitude_e7,
                                longitude_e7,
                            }
                        }),
                        avatar_model: avaia.avatar_model,
                    }),
                },
            ),
            Err(error) => {
                tracing::error!(%error, "reading Telegram Bond state failed");
                no_store_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "profile_unavailable",
                    "The Bond state is unavailable.",
                )
            }
        },
        Ok(None) => no_store_error(
            StatusCode::UNAUTHORIZED,
            ActivationRefusal::AuthenticationRequired.code(),
            "Sign in from this chat.",
        ),
        Err(error) => {
            tracing::error!(%error, "reading Telegram Bond profile failed");
            no_store_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "profile_unavailable",
                "The Bond profile is unavailable.",
            )
        }
    }
}

async fn chat_activation(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(query): Json<ChatActivationQuery>,
) -> Response {
    let (subject, now) = match verified_chat_caller(&host, principal, &query, "chat") {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    chat_activation_answer_of(
        host.repository
            .telegram_chat_activation_state(&subject, query.provider_actor_id, now)
            .await,
    )
}

async fn chat_activation_answer(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(answer): Json<ChatActivationAnswer>,
) -> Response {
    let (subject, now) = match verified_chat_caller(&host, principal, &answer.chat(), "chat") {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    chat_activation_answer_of(
        host.repository
            .answer_telegram_chat_activation(
                &subject,
                answer.provider_actor_id,
                &answer.request_id,
                answer.approve,
                now,
            )
            .await,
    )
}

/// The bot behind the signature, with the clock and its own budget.
fn notification_caller(
    host: &LoginHost,
    principal: Option<Extension<AuthorizedLoginBot>>,
) -> Result<(String, u64), Box<Response>> {
    let Some(Extension(AuthorizedLoginBot(subject))) = principal else {
        return Err(Box::new(refusal(
            LoginStartRefusal::ServiceAuthenticationRequired,
        )));
    };
    let Some(now) = now_unix_seconds() else {
        return Err(Box::new(refusal(
            LoginStartRefusal::LoginServiceUnavailable,
        )));
    };
    // The bot asks about once a second.
    if let Err(retry) = host
        .attempts
        .consume(format!("notifications:{subject}"), now, 240, 60)
    {
        return Err(Box::new(rate_limited(
            refusal(LoginStartRefusal::LoginRateLimited),
            retry,
        )));
    }
    Ok((subject, now))
}

async fn decide_admin_request(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(request): Json<AdminDecisionRequest>,
) -> Response {
    let (subject, now) = match verified_chat_caller(&host, principal, &request.chat, "admin") {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    if !request.is_valid() {
        return refusal(LoginStartRefusal::InvalidProviderEvidence);
    }
    match host
        .repository
        .decide_admin_inbox_request(&subject, &request, now)
        .await
    {
        Ok(outcome) => no_store_json(StatusCode::OK, outcome),
        Err(error) => {
            tracing::error!(%error, "deciding admin request failed");
            refusal(LoginStartRefusal::LoginServiceUnavailable)
        }
    }
}

async fn pull_admin_deliveries(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(request): Json<NotificationPullRequest>,
) -> Response {
    let (subject, now) = match notification_caller(&host, principal) {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    if !request.is_valid() {
        return refusal(LoginStartRefusal::InvalidProviderEvidence);
    }
    match host
        .repository
        .claim_admin_inbox_deliveries(&subject, request.limit, now)
        .await
    {
        Ok(deliveries) => no_store_json(StatusCode::OK, AdminDeliveryPull { deliveries }),
        Err(error) => {
            tracing::error!(%error, "claiming admin inbox deliveries failed");
            refusal(LoginStartRefusal::LoginServiceUnavailable)
        }
    }
}

async fn acknowledge_admin_delivery(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(ack): Json<AdminDeliveryAck>,
) -> Response {
    let (subject, now) = match notification_caller(&host, principal) {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    if !ack.is_valid() {
        return refusal(LoginStartRefusal::InvalidProviderEvidence);
    }
    match host
        .repository
        .acknowledge_admin_inbox_delivery(&subject, &ack, now)
        .await
    {
        Ok(acknowledged) => no_store_json(
            StatusCode::OK,
            serde_json::json!({ "acknowledged": acknowledged }),
        ),
        Err(error) => {
            tracing::error!(%error, "acknowledging admin inbox delivery failed");
            refusal(LoginStartRefusal::LoginServiceUnavailable)
        }
    }
}

async fn pull_speech(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(request): Json<NotificationPullRequest>,
) -> Response {
    let (subject, now) = match notification_caller(&host, principal) {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    if !request.is_valid() || request.limit > nilxone_api::bot_speech::MAX_BATCH {
        return refusal(LoginStartRefusal::InvalidProviderEvidence);
    }
    match host
        .repository
        .claim_speech_deliveries(&subject, request.limit, now)
        .await
    {
        Ok(deliveries) => no_store_json(StatusCode::OK, SpeechPull { deliveries }),
        Err(_) => {
            tracing::error!("pulling spoken line deliveries failed");
            refusal(LoginStartRefusal::LoginServiceUnavailable)
        }
    }
}

async fn acknowledge_speech(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(ack): Json<SpeechAck>,
) -> Response {
    let (subject, now) = match notification_caller(&host, principal) {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    if !ack.is_valid() {
        return refusal(LoginStartRefusal::InvalidProviderEvidence);
    }
    match host
        .repository
        .acknowledge_speech_delivery(&subject, &ack, now)
        .await
    {
        Ok(acknowledged) => no_store_json(
            StatusCode::OK,
            serde_json::json!({ "acknowledged": acknowledged }),
        ),
        Err(_) => {
            tracing::error!("acknowledging spoken line delivery failed");
            refusal(LoginStartRefusal::LoginServiceUnavailable)
        }
    }
}

async fn pull_notifications(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(request): Json<NotificationPullRequest>,
) -> Response {
    let (subject, now) = match notification_caller(&host, principal) {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    if !request.is_valid() {
        return refusal(LoginStartRefusal::InvalidProviderEvidence);
    }
    match host
        .repository
        .pull_bot_notifications(&subject, request.limit, now)
        .await
    {
        Ok(notifications) => no_store_json(StatusCode::OK, NotificationPull { notifications }),
        Err(error) => {
            tracing::error!(%error, "pulling bot notifications failed");
            refusal(LoginStartRefusal::LoginServiceUnavailable)
        }
    }
}

async fn acknowledge_notifications(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(ack): Json<NotificationAck>,
) -> Response {
    let (subject, _) = match notification_caller(&host, principal) {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    if !ack.is_valid() {
        return refusal(LoginStartRefusal::InvalidProviderEvidence);
    }
    match host
        .repository
        .acknowledge_bot_notifications(&subject, &ack.ids)
        .await
    {
        Ok(acknowledged) => no_store_json(
            StatusCode::OK,
            serde_json::json!({ "acknowledged": acknowledged }),
        ),
        Err(error) => {
            tracing::error!(%error, "acknowledging bot notifications failed");
            refusal(LoginStartRefusal::LoginServiceUnavailable)
        }
    }
}

async fn confirm_login(
    State(host): State<LoginHost>,
    principal: Option<Extension<AuthorizedLoginBot>>,
    Json(request): Json<LoginConfirmRequest>,
) -> Response {
    let Some(Extension(AuthorizedLoginBot(subject))) = principal else {
        return confirm_refusal(LoginConfirmRefusal::ServiceAuthenticationRequired);
    };
    let Some(chat) = host.chat.as_ref() else {
        return confirm_refusal(LoginConfirmRefusal::LoginServiceUnavailable);
    };
    if request.validate().is_err()
        || i64::try_from(request.provider_actor_id).ok() != Some(request.chat_id)
    {
        return confirm_refusal(LoginConfirmRefusal::InvalidProviderEvidence);
    }
    let Some(now) = now_unix_seconds() else {
        return confirm_refusal(LoginConfirmRefusal::LoginServiceUnavailable);
    };
    let limit_key = format!("confirm:{subject}:{}", request.provider_actor_id);
    // The bot asks about every 2.5 s while the browser step runs.
    if let Err(retry) = host.attempts.consume(limit_key, now, 40, 60) {
        return rate_limited(
            confirm_refusal(LoginConfirmRefusal::LoginServiceUnavailable),
            retry,
        );
    }
    let signed_in = match host
        .repository
        .confirm_telegram_login(
            &subject,
            request.provider_actor_id,
            request.chat_id,
            request.message_id,
            now,
            now.saturating_add(chat.session_ttl_seconds),
        )
        .await
    {
        Ok(Some(signed_in)) => signed_in,
        Ok(None) => {
            let failed = host
                .repository
                .telegram_login_failed(
                    &subject,
                    request.provider_actor_id,
                    request.chat_id,
                    request.message_id,
                    now,
                )
                .await
                .unwrap_or_else(|error| {
                    tracing::error!(%error, "reading a Telegram login failure failed");
                    false
                });
            return confirm_refusal(if failed {
                LoginConfirmRefusal::LoginFailed
            } else {
                LoginConfirmRefusal::ConfirmationNotFound
            });
        }
        Err(error) => {
            tracing::error!(%error, "Telegram login confirmation failed");
            return confirm_refusal(LoginConfirmRefusal::LoginServiceUnavailable);
        }
    };
    let profile = signed_in.owner.public_profile();
    // A first sign-in gets its Bond, as in the browser. Without one the chat
    // session would be a profile nobody can play: sign it out again.
    if let Some(provisioning) = chat.provisioning.as_ref()
        && let Err(failure) = provisioning
            .provision_new_bond(&profile.profile_id, now)
            .await
    {
        tracing::error!(
            ?failure,
            "Telegram chat sign-in could not provision its Bond"
        );
        if let Err(error) = host
            .repository
            .close_telegram_chat_session(&subject, request.provider_actor_id, now)
            .await
        {
            tracing::error!(%error, "closing an unprovisioned Telegram chat session failed");
        }
        return confirm_refusal(LoginConfirmRefusal::LoginServiceUnavailable);
    }
    no_store_json(
        StatusCode::OK,
        LoginConfirmResponse {
            profile_id: profile.profile_id.clone(),
            pub_dress: profile.pub_dress.clone(),
            active: signed_in.active,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, header},
    };
    use nilxone_identity::aiaiaiai_sign_in::SignInClientConfig;
    use tower::ServiceExt;

    async fn host(client: SignInClient, chat: Option<ChatSignIn>) -> LoginHost {
        LoginHost {
            repository: PublicInfoRepository::connect("sqlite::memory:")
                .await
                .unwrap(),
            client,
            authority: Authority::from_bot_token("123456:test-bot-token").unwrap(),
            chat: chat.map(Arc::new),
            attempts: AttemptLimiter::default(),
        }
    }

    fn chat() -> ChatSignIn {
        ChatSignIn {
            provisioning: None,
            session_ttl_seconds: 3_600,
        }
    }

    fn offline_client() -> SignInClient {
        SignInClient::new(
            SignInClientConfig::public(
                "https://auth.aiaiaiai.org",
                Some("http://127.0.0.1:0"),
                "0x1",
                "https://nilx.one/api/v1/telegram/login/callback",
            )
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn an_issuer_error_tells_the_bot_its_login_failed() {
        let host = host(offline_client(), Some(chat())).await;
        let now = now_unix_seconds().unwrap();
        let started = host
            .repository
            .start_telegram_login(
                &host.client,
                "test-bot",
                &LoginStartRequest {
                    version: 1,
                    provider: "telegram".into(),
                    provider_actor_id: 42,
                    chat_id: 42,
                    message_id: 7,
                },
                now,
            )
            .await
            .unwrap()
            .unwrap();
        let url = url::Url::parse(&started.authorization_url).unwrap();
        let state = url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned();
        let app = router(host.clone());
        let public = public_router(host);
        let code = |response: Response| async move {
            let status = response.status();
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            (status, body["error"]["code"].as_str().unwrap().to_owned())
        };
        let waiting = app
            .clone()
            .oneshot(confirm_request(true, 42, 42, 7))
            .await
            .unwrap();
        assert_eq!(
            code(waiting).await,
            (
                StatusCode::NOT_FOUND,
                "login_confirmation_not_found".to_owned()
            )
        );
        let refused = public
            .oneshot(
                Request::get(format!("{CALLBACK_PATH}?error=access_denied&state={state}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::SEE_OTHER);
        let failed = app
            .clone()
            .oneshot(confirm_request(true, 42, 42, 7))
            .await
            .unwrap();
        assert_eq!(
            code(failed).await,
            (StatusCode::GONE, "login_failed".to_owned())
        );
        let other_message = app.oneshot(confirm_request(true, 42, 42, 8)).await.unwrap();
        assert_eq!(other_message.status(), StatusCode::NOT_FOUND);
    }

    fn confirm_request(trusted: bool, actor: u64, chat: i64, message_id: i32) -> Request<Body> {
        let mut request = Request::post(CONFIRM_PATH)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({
                    "version": 1, "provider": "telegram", "provider_actor_id": actor,
                    "chat_id": chat, "message_id": message_id
                })
                .to_string(),
            ))
            .unwrap();
        if trusted {
            request
                .extensions_mut()
                .insert(AuthorizedLoginBot("test-bot".into()));
        }
        request
    }

    fn bot_request(trusted: bool, path: &str, body: serde_json::Value) -> Request<Body> {
        let mut request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        if trusted {
            request
                .extensions_mut()
                .insert(AuthorizedLoginBot("test-bot".into()));
        }
        request
    }

    #[tokio::test]
    async fn the_chat_reads_and_answers_activation_only_as_the_bot_for_its_own_session() {
        let app = router(host(offline_client(), Some(chat())).await);
        let sender = serde_json::json!({
            "version": 1, "provider": "telegram", "provider_actor_id": 42, "chat_id": 42
        });
        let answer = serde_json::json!({
            "version": 1, "provider": "telegram", "provider_actor_id": 42, "chat_id": 42,
            "request_id": "a".repeat(32), "approve": true
        });
        for (path, body) in [
            (CHAT_PROFILE_PATH, sender.clone()),
            (CHAT_ACTIVATION_PATH, sender.clone()),
            (CHAT_ACTIVATION_ANSWER_PATH, answer.clone()),
        ] {
            let untrusted = app
                .clone()
                .oneshot(bot_request(false, path, body.clone()))
                .await
                .unwrap();
            assert_eq!(untrusted.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                error_code(untrusted).await,
                "service_authentication_required"
            );
            // A chat that never signed in has no activation to read or answer.
            let unsigned = app
                .clone()
                .oneshot(bot_request(true, path, body))
                .await
                .unwrap();
            assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                error_code(unsigned).await,
                "provider_authentication_required"
            );
        }
        let other_chat = app
            .clone()
            .oneshot(bot_request(
                true,
                CHAT_ACTIVATION_PATH,
                serde_json::json!({
                    "version": 1, "provider": "telegram", "provider_actor_id": 42, "chat_id": 43
                }),
            ))
            .await
            .unwrap();
        assert_eq!(other_chat.status(), StatusCode::UNPROCESSABLE_ENTITY);
        // Without chat sign-in the routes are not mounted.
        let bare = router(host(offline_client(), None).await);
        let missing = bare
            .oneshot(bot_request(true, CHAT_ACTIVATION_PATH, sender))
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_bot_pulls_and_acknowledges_only_behind_its_signature() {
        let app = router(host(offline_client(), Some(chat())).await);
        let pull = serde_json::json!({"version": 1, "limit": 10});
        let untrusted = app
            .clone()
            .oneshot(bot_request(false, NOTIFICATIONS_PULL_PATH, pull.clone()))
            .await
            .unwrap();
        assert_eq!(untrusted.status(), StatusCode::UNAUTHORIZED);
        let pulled = app
            .clone()
            .oneshot(bot_request(true, NOTIFICATIONS_PULL_PATH, pull))
            .await
            .unwrap();
        assert_eq!(pulled.status(), StatusCode::OK);
        let body = to_bytes(pulled.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"notifications": []})
        );
        let too_many = app
            .clone()
            .oneshot(bot_request(
                true,
                NOTIFICATIONS_PULL_PATH,
                serde_json::json!({"version": 1, "limit": 51}),
            ))
            .await
            .unwrap();
        assert_eq!(too_many.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let acked = app
            .oneshot(bot_request(
                true,
                NOTIFICATIONS_ACK_PATH,
                serde_json::json!({"version": 1, "ids": [1, 2]}),
            ))
            .await
            .unwrap();
        assert_eq!(acked.status(), StatusCode::OK);
        let body = to_bytes(acked.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"acknowledged": 0})
        );
    }

    #[tokio::test]
    async fn chat_location_refuses_unsigned_and_unbound_requests() {
        // In production the host shares the identity database, so the write
        // sees Bonds and their locations; give the test the same schema.
        let url = "sqlite:file:chat-location?mode=memory&cache=shared";
        let _identity = nilxone_identity::IdentityRepository::connect(url)
            .await
            .unwrap();
        let mut shared = host(offline_client(), Some(chat())).await;
        shared.repository = PublicInfoRepository::connect(url).await.unwrap();
        LegacyBondMigrationRepository::prepare(shared.repository.clone())
            .await
            .unwrap();
        let app = router(shared);
        let sender = serde_json::json!({
            "chat": {"version": 1, "provider": "telegram", "provider_actor_id": 42, "chat_id": 42},
            "latitude": 50.45, "longitude": 30.52, "observed_at": now_unix_seconds().unwrap()
        });
        let response = app
            .clone()
            .oneshot(bot_request(false, CHAT_LOCATION_PATH, sender.clone()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = app
            .oneshot(bot_request(true, CHAT_LOCATION_PATH, sender))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(error_code(response).await, "location_not_applied");
    }

    #[tokio::test]
    async fn hosted_walk_requires_chat_and_advances_without_refresh() {
        use nilxone_identity::{AvaiaLocation, AvaiaPubDress, DecimalU64, GeoCoordinate, PubDress};

        let url = "sqlite:file:chat-walk?mode=memory&cache=shared";
        let legacy = nilxone_identity::IdentityRepository::connect(url)
            .await
            .unwrap();
        let mut shared = host(offline_client(), Some(chat())).await;
        shared.repository = PublicInfoRepository::connect(url).await.unwrap();
        LegacyBondMigrationRepository::prepare(shared.repository.clone())
            .await
            .unwrap();
        let now = now_unix_seconds().unwrap();
        let owner: PubDress = "0x1owner".parse().unwrap();
        shared
            .repository
            .seed_active_chat_for_test("test-bot", 7, owner.as_str(), i64::try_from(now).unwrap())
            .await
            .unwrap();
        legacy
            .configure_owned_avaia(&owner, &AvaiaPubDress::derive_default(&owner), now)
            .await
            .unwrap();
        let a = GeoCoordinate::new(305_000_000, 504_000_000).unwrap();
        let b = GeoCoordinate::new(305_000_010, 504_000_000).unwrap();
        legacy
            .write_avaia_location(&owner, AvaiaLocation::new(a, DecimalU64::new(now)))
            .await
            .unwrap();
        // The catalogue is data: approved by the operator, read per request.
        assert_eq!(
            legacy
                .operator_approve_walk_route("gate", vec![a, b], now)
                .await
                .unwrap(),
            nilxone_identity::walk_routes::ApproveOutcome::Approved
        );
        let app = router(shared);
        let send = |trusted: bool, command: serde_json::Value| {
            let body = serde_json::json!({
                "chat": {"version": 1, "provider": "telegram", "provider_actor_id": 7, "chat_id": 7},
                "command": command,
            });
            app.clone().oneshot(bot_request(trusted, walk::PATH, body))
        };
        let start = serde_json::json!({"kind": "start", "route": "gate", "run_id": "a".repeat(32)});
        let denied = send(false, start.clone()).await.unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let accepted = send(true, start).await.unwrap();
        assert_eq!(accepted.status(), StatusCode::OK);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let location = legacy.read_avaia_location(&owner).await.unwrap().unwrap();
                if location.coordinate == b {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let read = send(true, serde_json::json!({"kind": "read"}))
            .await
            .unwrap();
        let bytes = to_bytes(read.into_body(), 4096).await.unwrap();
        let state: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(state["checkpoint"]["arrived"], true);
    }

    #[tokio::test]
    async fn chat_avatar_is_signed_bound_and_answers_in_contract_codes() {
        let url = "sqlite:file:chat-avatar?mode=memory&cache=shared";
        let _identity = nilxone_identity::IdentityRepository::connect(url)
            .await
            .unwrap();
        let mut shared = host(offline_client(), Some(chat())).await;
        shared.repository = PublicInfoRepository::connect(url).await.unwrap();
        LegacyBondMigrationRepository::prepare(shared.repository.clone())
            .await
            .unwrap();
        let repository = shared.repository.clone();
        let app = router(shared);
        let choice = |actor: u64, id: &str, body: &str, model: &str| {
            serde_json::json!({
                "chat": {"version": 1, "provider": "telegram", "provider_actor_id": actor, "chat_id": actor},
                "action_id": id.repeat(32), "body": body, "model": model
            })
        };
        let send = |trusted: bool, body: serde_json::Value| {
            app.clone()
                .oneshot(bot_request(trusted, CHAT_AVATAR_PATH, body))
        };

        let response = send(false, choice(42, "a", "bond", "kai-study"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            error_code(response).await,
            "service_authentication_required"
        );
        let response = send(true, choice(42, "a", "bond", "avaia")).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(error_code(response).await, "unknown_avatar_model");
        let response = send(true, choice(42, "A", "bond", "kai-study"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(error_code(response).await, "invalid_action_id");
        // A chat with no session chooses nothing.
        let response = send(true, choice(42, "a", "bond", "kai-study"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            error_code(response).await,
            "provider_authentication_required"
        );

        // The active chat of a bound Bond: stored, repeated, read back.
        let now = i64::try_from(now_unix_seconds().unwrap()).unwrap();
        repository
            .seed_active_chat_for_test("test-bot", 7, "0x1owner", now)
            .await
            .unwrap();
        for _ in 0..2 {
            let response = send(true, choice(7, "b", "bond", "kai-study"))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
        let response = send(true, choice(7, "b", "bond", "adam-study"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(error_code(response).await, "action_id_reused");
        let response = send(true, choice(7, "c", "avaia", "avaia")).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(error_code(response).await, "avaia_unavailable");
        let response = app
            .clone()
            .oneshot(bot_request(
                true,
                CHAT_PROFILE_PATH,
                serde_json::json!({
                    "version": 1, "provider": "telegram", "provider_actor_id": 7, "chat_id": 7
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let profile: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(profile["avatar_model"], "kai-study", "{profile}");
        // The subscription section reads the Core clock; none was bought.
        let response = app
            .clone()
            .oneshot(bot_request(
                true,
                CHAT_PROFILE_PATH,
                serde_json::json!({
                    "version": 1, "provider": "telegram", "provider_actor_id": 7, "chat_id": 7,
                    "section": "subscription"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, serde_json::json!({"subscription": {"kind": "none"}}));
        let response = app
            .clone()
            .oneshot(bot_request(
                true,
                CHAT_PROFILE_PATH,
                serde_json::json!({
                    "version": 1, "provider": "telegram", "provider_actor_id": 7, "chat_id": 7,
                    "section": "memberships"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, serde_json::json!({"memberships": []}));
    }

    async fn error_code(response: Response) -> String {
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        body["error"]["code"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn confirm_is_mounted_only_with_chat_sign_in() {
        let without = router(host(offline_client(), None).await);
        assert_eq!(
            without
                .oneshot(confirm_request(true, 42, 42, 7))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let app = router(host(offline_client(), Some(chat())).await);
        let unauthenticated = app
            .clone()
            .oneshot(confirm_request(false, 42, 42, 7))
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        let other_chat = app
            .clone()
            .oneshot(confirm_request(true, 42, 41, 7))
            .await
            .unwrap();
        assert_eq!(other_chat.status(), StatusCode::UNPROCESSABLE_ENTITY);
        // No browser step finished for this message: never a session.
        let unconfirmed = app.oneshot(confirm_request(true, 42, 42, 7)).await.unwrap();
        assert_eq!(unconfirmed.status(), StatusCode::NOT_FOUND);
        assert_eq!(unconfirmed.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            error_code(unconfirmed).await,
            "login_confirmation_not_found"
        );
    }

    #[tokio::test]
    async fn the_page_reads_its_progress_by_state_and_learns_nothing_else() {
        let host = host(offline_client(), Some(chat())).await;
        let now = now_unix_seconds().unwrap();
        let started = host
            .repository
            .start_telegram_login(
                &host.client,
                "test-bot",
                &LoginStartRequest {
                    version: 1,
                    provider: "telegram".into(),
                    provider_actor_id: 42,
                    chat_id: 42,
                    message_id: 7,
                },
                now,
            )
            .await
            .unwrap()
            .unwrap();
        let state = url::Url::parse(&started.authorization_url)
            .unwrap()
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned();
        let redirected = result_redirect(&host, Some(&state));
        let location = redirected.headers()[header::LOCATION].to_str().unwrap();
        assert_eq!(
            location,
            format!("https://auth.aiaiaiai.org/0x1/telegram/result?client_id=0x1#state={state}")
        );
        let public = public_router(host.clone());
        let read = |uri: String| {
            let public = public.clone();
            async move {
                let response = public
                    .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                let status = response.status();
                assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
                assert_eq!(
                    response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
                    "https://auth.aiaiaiai.org"
                );
                let body = to_bytes(response.into_body(), 4096).await.unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                )
            }
        };
        assert_eq!(
            read(format!("{PROGRESS_PATH}?state={state}")).await,
            (StatusCode::OK, serde_json::json!({"stage": "waiting"}))
        );
        public
            .clone()
            .oneshot(
                Request::get(format!("{CALLBACK_PATH}?error=access_denied&state={state}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            read(format!("{PROGRESS_PATH}?state={state}")).await,
            (StatusCode::OK, serde_json::json!({"stage": "failed"}))
        );
        for uri in [
            PROGRESS_PATH.to_owned(),
            format!("{PROGRESS_PATH}?state=short"),
            format!("{PROGRESS_PATH}?state={}", "s".repeat(32)),
        ] {
            let (status, body) = read(uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(body["error"]["code"], "login_not_found");
        }
    }

    #[tokio::test]
    async fn callback_is_public_and_refuses_malformed_or_unknown_state_without_detail() {
        let app = public_router(host(offline_client(), Some(chat())).await);
        let bare = app
            .clone()
            .oneshot(Request::get(CALLBACK_PATH).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(bare.status(), StatusCode::BAD_REQUEST);
        assert_eq!(error_code(bare).await, "invalid_callback");
        let recorded = "s".repeat(32);
        for (uri, fragment) in [
            (format!("{CALLBACK_PATH}?code=c"), String::new()),
            (format!("{CALLBACK_PATH}?state=short&code=c"), String::new()),
            // AIS refused the request before any sign-in page; the refusal is
            // recorded for the state, so the result page may read it.
            (
                format!("{CALLBACK_PATH}?error=invalid_scope&state={recorded}"),
                format!("state={recorded}"),
            ),
            (
                format!("{CALLBACK_PATH}?error=access_denied"),
                String::new(),
            ),
            (
                format!("{CALLBACK_PATH}?error=access_denied&state=short"),
                String::new(),
            ),
        ] {
            let response = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let location = response.headers()[header::LOCATION].to_str().unwrap();
            assert!(
                location.ends_with(&format!("/0x1/telegram/result?client_id=0x1#{fragment}")),
                "{location}"
            );
            assert!(!location.contains("code=") && !location.contains("outcome="));
            assert!(!response.headers().contains_key(header::SET_COOKIE));
        }
    }

    #[test]
    fn only_oauth_shaped_error_codes_reach_the_log() {
        assert_eq!(loggable_error_code("invalid_scope"), "invalid_scope");
        assert_eq!(loggable_error_code("access_denied"), "access_denied");
        for crafted in [
            "",
            "Invalid_Scope",
            "invalid scope",
            "x\nforged=1",
            &"a".repeat(65),
        ] {
            assert_eq!(loggable_error_code(crafted), "unrecognized", "{crafted:?}");
        }
    }

    #[tokio::test]
    async fn private_update_requires_a_verified_caller_and_recovers_the_same_link() {
        let callback = "https://nilx.one/api/v1/telegram/login/callback";
        let client =
            SignInClientConfig::public("https://auth.aiaiaiai.org", None, "0x1", callback).unwrap();
        let app = router(host(SignInClient::new(client), None).await);
        let send = |trusted, chat| {
            let mut request = Request::post(START_PATH)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-workload-subject", "test-bot")
                .body(Body::from(
                    serde_json::json!({
                        "version": 1, "provider": "telegram", "provider_actor_id": 42,
                        "chat_id": chat, "message_id": 7
                    })
                    .to_string(),
                ))
                .unwrap();
            if trusted {
                request
                    .extensions_mut()
                    .insert(AuthorizedLoginBot("test-bot".into()));
            }
            app.clone().oneshot(request)
        };
        assert_eq!(
            send(false, 42).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(true, 41).await.unwrap().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let mut links = Vec::new();
        for _ in 0..2 {
            let response = send(true, 42).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert!(!response.headers().contains_key(header::SET_COOKIE));
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let started: nilxone_api::bot_login::LoginStartResponse =
                serde_json::from_slice(&bytes).unwrap();
            assert!(started.has_valid_ttl());
            let url = url::Url::parse(&started.authorization_url).unwrap();
            assert_eq!(url.path(), "/0x1");
            assert!(
                url.query_pairs()
                    .any(|(k, v)| k == "redirect_uri" && v == callback)
            );
            links.push(url);
        }
        assert_eq!(links[0], links[1]);
    }

    #[tokio::test]
    async fn rate_limit_is_isolated_per_telegram_actor() {
        let callback = "https://nilx.one/api/v1/telegram/login/callback";
        let client =
            SignInClientConfig::public("https://auth.aiaiaiai.org", None, "0x1", callback).unwrap();
        let app = router(host(SignInClient::new(client), None).await);
        let send = |actor: u64, message_id: i32| {
            let mut request = Request::post(START_PATH)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "version": 1, "provider": "telegram",
                        "provider_actor_id": actor, "chat_id": actor as i64,
                        "message_id": message_id
                    })
                    .to_string(),
                ))
                .unwrap();
            request
                .extensions_mut()
                .insert(AuthorizedLoginBot("test-bot".into()));
            app.clone().oneshot(request)
        };
        for message_id in 1..=30 {
            assert_eq!(
                send(42, message_id).await.unwrap().status(),
                StatusCode::OK,
                "actor 42 message {message_id}"
            );
        }
        let limited = send(42, 31).await.unwrap();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(limited.headers().contains_key(RETRY_AFTER));
        assert_eq!(
            send(43, 1).await.unwrap().status(),
            StatusCode::OK,
            "a different actor keeps its own budget"
        );
    }
}
