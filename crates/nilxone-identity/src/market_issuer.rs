// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! The 0x1 issuer side of 0xda-market's Special orders paid in seeds.
//!
//! Market owns offers and orders; Identity owns the wallet and the grant. This
//! worker polls Market's issuer API, claims a pending order, debits seeds and
//! grants Special in one SQLite transaction keyed by the order id, then reports
//! the outcome. A committed receipt is always confirmed, never rejected, so a
//! crash between the debit and the report can only lead to a repeated
//! confirmation, never to a second debit or an order lost after payment.
//!
//! An order is authorized either by the browser visit that placed it (its 0x1
//! session must still be active) or by the Telegram account that placed it
//! (it must still be bound to the recipient Bond). A purchase that grants time
//! at once is refused with `special_active` while the Bond holds Special; a
//! paid item is not, because it starts no time and activation decides what
//! happens to the time left.
//!
//! It is off unless `MARKET_ISSUER_WORKER=1`, and it has no HTTP route: no
//! browser or user can reach the debit.

use std::{future::Future, sync::Arc, time::Duration};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tracing::{error, info, warn};

use nilxone_contracts::{SpecialSeedsOrder, special_seeds_term_months};

use crate::{
    IdentityRepository,
    aiaiaiai_sign_in::purchase::{AisAuthority, PurchaseAuthority, settle_claims, verify_permit},
    repository::{IssuerSpecialOrderSnapshot, SpecialSeedsOutcome, SpendAuthorization},
};

pub const ISSUER: &str = "0x1";
pub(crate) const VISIT_PROVIDER: &str = "nilx_visit";
/// A channel account bound to the Bond: Market snapshots the Telegram account
/// that ordered, and this service checks it still holds the recipient Bond.
pub(crate) const TELEGRAM_PROVIDER: &str = "telegram";
/// Market's only subscription term policy. Core's `grant_special_months`
/// applies it; this service never computes a calendar month itself.
pub const TERM_POLICY: &str = "calendar_months_utc";
const PAGE_LIMIT: u32 = 50;
/// A tick reads at most this many pages per status, so one huge backlog
/// cannot starve the next tick; the following tick continues where it is.
const MAX_PAGES_PER_TICK: usize = 20;
const DEFAULT_MARKET_ISSUER_URL: &str = "https://0xda-market.nilx.one/issuer";

/// Rejection codes the issuer reports to Market. None of them follows a debit.
pub mod rejection {
    pub const INVALID_TERMS: &str = "invalid_terms";
    pub const VISIT_UNKNOWN: &str = "visit_unknown";
    pub const VISIT_EXPIRED: &str = "visit_expired";
    pub const RECIPIENT_MISMATCH: &str = "recipient_mismatch";
    pub const INSUFFICIENT_SEEDS: &str = "insufficient_seeds";
    pub const SESSION_CHANGED: &str = "session_changed";
    /// The ordering channel account is not (or no longer) bound to the Bond.
    pub const ACCOUNT_UNLINKED: &str = "account_unlinked";
    /// The Bond already holds Special and the order would grant time at once;
    /// such a purchase never stacks. A paid item is exempt.
    pub const SPECIAL_ACTIVE: &str = "special_active";
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct IssuerOrder {
    pub id: String,
    pub attributes: IssuerOrderAttributes,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct IssuerOrderAttributes {
    pub sku: String,
    pub denomination: String,
    pub issuer: String,
    pub amount_minor: u64,
    pub price_id: u64,
    pub recipient_subject: String,
    pub link_provider: String,
    pub link_provider_user_id: String,
    pub status: String,
    pub created_at: String,
    #[serde(default)]
    pub term: Option<IssuerOrderTerm>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct IssuerOrderTerm {
    pub months: u32,
    pub policy: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IssuerOrderPage {
    pub orders: Vec<IssuerOrder>,
    pub next_cursor: Option<String>,
}

/// What Market checks against its frozen order before it records fulfilment.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct IssuerConfirmation {
    pub issuer_reference: String,
    pub amount_minor: u64,
    pub denomination: String,
    pub recipient_subject: String,
    pub term_months: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum MarketIssuerError {
    #[error("market issuer API is unavailable")]
    Unavailable,
    #[error("market issuer API answered {0}")]
    Status(u16),
    #[error("market issuer API answered an unreadable body")]
    Malformed,
}

/// Market's issuer API, as the worker needs it.
pub trait MarketIssuerApi: Send + Sync {
    fn orders(
        &self,
        status: &str,
        cursor: Option<&str>,
    ) -> impl Future<Output = Result<IssuerOrderPage, MarketIssuerError>> + Send;
    fn claim(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<IssuerOrder, MarketIssuerError>> + Send;
    fn fulfil(
        &self,
        id: &str,
        confirmation: &IssuerConfirmation,
    ) -> impl Future<Output = Result<IssuerOrder, MarketIssuerError>> + Send;
    fn reject(
        &self,
        id: &str,
        code: &str,
    ) -> impl Future<Output = Result<IssuerOrder, MarketIssuerError>> + Send;
}

/// How one order ended in this pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Settlement {
    Fulfilled,
    Rejected(&'static str),
    /// Another issuer decision exists already (expired, cancelled, done), or the order is
    /// a Telegram order that only its AIS permit can authorize.
    Skipped,
    /// Left processing for an operator: a committed receipt disagrees with it.
    Held,
}

pub struct MarketIssuerWorker<M> {
    issue_items: bool,
    repository: IdentityRepository,
    market: M,
    now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// Where the next tick resumes the `processing` scan. Held orders stay
    /// processing forever; resuming instead of restarting means a backlog of
    /// them can never hide a later order from recovery.
    recovery_cursor: std::sync::Mutex<Option<String>>,
}

impl<M: MarketIssuerApi> MarketIssuerWorker<M> {
    pub fn new(
        repository: IdentityRepository,
        market: M,
        now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            issue_items: false,
            repository,
            market,
            now_ms,
            recovery_cursor: std::sync::Mutex::new(None),
        }
    }

    /// Select after the host can collect and activate paid inventory items.
    #[must_use]
    pub fn with_paid_items(mut self) -> Self {
        self.issue_items = true;
        self
    }

    /// Recovers claimed orders first, then takes new ones. One failing order
    /// does not stop the others; it is retried on the next tick.
    ///
    /// Each status is read for at most `MAX_PAGES_PER_TICK` pages. Recovery
    /// resumes where the previous tick stopped and starts over only after it
    /// reached the end, so every processing order is visited within
    /// `ceil(backlog / (MAX_PAGES_PER_TICK * PAGE_LIMIT))` ticks. Pending
    /// orders leave the queue once claimed, so their scan always starts over.
    pub async fn tick(&self) -> Result<(), MarketIssuerError> {
        let resume = self.recovery_cursor().clone();
        let stopped = self.scan("processing", resume).await?;
        *self.recovery_cursor() = stopped;
        self.scan("pending", None).await?;
        Ok(())
    }

    /// Reads up to `MAX_PAGES_PER_TICK` pages from `cursor` and handles each
    /// order. Returns where to resume, or `None` once the queue's end is read.
    async fn scan(
        &self,
        status: &str,
        mut cursor: Option<String>,
    ) -> Result<Option<String>, MarketIssuerError> {
        for _ in 0..MAX_PAGES_PER_TICK {
            let page = self.market.orders(status, cursor.as_deref()).await?;
            for order in &page.orders {
                match self.handle(order).await {
                    Ok(outcome) => {
                        info!(order = %order.id, ?outcome, "market issuer order handled")
                    }
                    Err(failure) => {
                        warn!(order = %order.id, %failure, "market issuer order deferred")
                    }
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(None);
            }
        }
        Ok(cursor)
    }

    fn recovery_cursor(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        // A poisoned lock only means a panic elsewhere; the cursor is a hint.
        self.recovery_cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub async fn handle(&self, order: &IssuerOrder) -> Result<Settlement, WorkerFailure> {
        // A Telegram order is authorized by the buyer's AIS permit, which the poller
        // never holds: `settle_ais_permit` claims and settles it. Claiming it here
        // would start a debit no permit authorizes, and a later pass would repeat it.
        if order.attributes.link_provider == TELEGRAM_PROVIDER {
            return Ok(Settlement::Skipped);
        }
        let order = match order.attributes.status.as_str() {
            "processing" => order.clone(),
            "pending" => self.market.claim(&order.id).await?,
            _ => return Ok(Settlement::Skipped),
        };
        // An expired authorization comes back rejected from the claim.
        if order.attributes.status != "processing" {
            return Ok(Settlement::Skipped);
        }
        self.settle(&order).await
    }

    async fn settle(&self, order: &IssuerOrder) -> Result<Settlement, WorkerFailure> {
        let attributes = &order.attributes;
        let terms = valid_terms(attributes);
        // A receipt means the debit and grant are committed, so it is looked up
        // before anything can reject: a paid order is only ever confirmed, or
        // held for an operator when Market's view of it no longer matches.
        // The SKU fixes the term; the receipt's duration is what that term came
        // to on the clock at the time, so it is never recomputed here.
        if let Some(receipt) = self
            .repository
            .find_special_seeds_receipt(&order.id)
            .await?
        {
            let same = receipt.sku == attributes.sku
                && receipt.price_id == attributes.price_id
                && receipt.amount_minor == attributes.amount_minor;
            return match terms {
                Some(months) if same => self.fulfil(order, months).await,
                _ => {
                    error!(order = %order.id, "committed receipt disagrees with the market order");
                    Ok(Settlement::Held)
                }
            };
        }
        let Some(months) = terms else {
            return self.reject(order, rejection::INVALID_TERMS).await;
        };

        let now_ms = (self.now_ms)();
        let (owner, authorization) = match attributes.link_provider.as_str() {
            VISIT_PROVIDER => {
                let Some(visit) = self
                    .repository
                    .find_market_visit(&attributes.link_provider_user_id)
                    .await?
                else {
                    return self.reject(order, rejection::VISIT_UNKNOWN).await;
                };
                if visit.recipient_pub_dress != attributes.recipient_subject {
                    return self.reject(order, rejection::RECIPIENT_MISMATCH).await;
                }
                if now_ms >= visit.spend_until_ms {
                    return self.reject(order, rejection::VISIT_EXPIRED).await;
                }
                (
                    visit.owner,
                    SpendAuthorization::Session(visit.session_token_hash),
                )
            }
            // `handle` never passes a Telegram order here, and `valid_terms` admits
            // only the visit and Telegram providers.
            _ => return self.reject(order, rejection::INVALID_TERMS).await,
        };

        let snapshot = IssuerSpecialOrderSnapshot {
            order_id: order.id.clone(),
            authorization,
            issuer: attributes.issuer.clone(),
            denomination: attributes.denomination.clone(),
            status: attributes.status.clone(),
            // The Bond's current handle; a rename after the visit still pays
            // from, and grants to, the same Bond.
            recipient_pub_dress: owner.as_str().to_owned(),
            sku: attributes.sku.clone(),
            price_id: attributes.price_id,
            amount_minor: attributes.amount_minor,
            term_months: months,
        };
        match self
            .repository
            .settle_special_order(&owner, &snapshot, now_ms, self.issue_items)
            .await?
        {
            SpecialSeedsOutcome::Granted
            | SpecialSeedsOutcome::IssuedItem
            | SpecialSeedsOutcome::AlreadyGranted => self.fulfil(order, months).await,
            SpecialSeedsOutcome::InsufficientSeeds => {
                self.reject(order, rejection::INSUFFICIENT_SEEDS).await
            }
            SpecialSeedsOutcome::InvalidTerms => self.reject(order, rejection::INVALID_TERMS).await,
            SpecialSeedsOutcome::SessionChanged => {
                self.reject(order, rejection::SESSION_CHANGED).await
            }
            SpecialSeedsOutcome::AccountUnlinked => {
                self.reject(order, rejection::ACCOUNT_UNLINKED).await
            }
            SpecialSeedsOutcome::SpecialActive => {
                self.reject(order, rejection::SPECIAL_ACTIVE).await
            }
            SpecialSeedsOutcome::ConflictingReplay => {
                error!(order = %order.id, "order id was committed under different terms");
                Ok(Settlement::Held)
            }
        }
    }

    /// Settle the checkout a buyer confirmed through AIS: the one call a host makes with the
    /// permit. AIS's keys are read, and refreshed once after a refusal, by `authority`.
    pub async fn settle_ais_permit(
        &self,
        authority: &AisAuthority,
        permit: &str,
    ) -> Result<Settlement, AisSettleError> {
        let keys = authority
            .current()
            .await
            .ok_or(AisSettleError::KeysUnavailable)?;
        let mut result = self
            .settle_with_authority(&authority.purchase(&keys), permit)
            .await;
        if matches!(result, Err(AisSettleError::Permit(_)))
            && let Some(fresh) = authority.refreshed().await
        {
            result = self
                .settle_with_authority(&authority.purchase(&fresh), permit)
                .await;
        }
        result
    }

    /// As `settle_ais_permit` under keys the caller already holds. The permit is verified
    /// against the authority the host pinned before Market is touched; Market's
    /// claim then freezes the order the permit's terms are matched to. A repeat
    /// finds the committed wallet operation and confirms the same order again.
    pub async fn settle_with_authority(
        &self,
        authority: &PurchaseAuthority<'_>,
        permit: &str,
    ) -> Result<Settlement, AisSettleError> {
        let now_ms = (self.now_ms)();
        let claims = verify_permit(permit, authority, now_ms / 1000)?;
        let order = self
            .market
            .claim(claims.order_id())
            .await
            .map_err(WorkerFailure::from)?;
        if order.attributes.status != "processing" {
            return Ok(Settlement::Skipped);
        }
        let Some(months) = valid_terms(&order.attributes) else {
            return Ok(self.reject(&order, rejection::INVALID_TERMS).await?);
        };
        let outcome = settle_claims(&self.repository, &claims, &order, now_ms)
            .await
            .map_err(WorkerFailure::from)?;
        let code = match outcome {
            SpecialSeedsOutcome::Granted
            | SpecialSeedsOutcome::IssuedItem
            | SpecialSeedsOutcome::AlreadyGranted => {
                return Ok(self.fulfil(&order, months).await?);
            }
            SpecialSeedsOutcome::InsufficientSeeds => rejection::INSUFFICIENT_SEEDS,
            SpecialSeedsOutcome::InvalidTerms => rejection::INVALID_TERMS,
            SpecialSeedsOutcome::SessionChanged => rejection::SESSION_CHANGED,
            SpecialSeedsOutcome::AccountUnlinked => rejection::ACCOUNT_UNLINKED,
            SpecialSeedsOutcome::SpecialActive => rejection::SPECIAL_ACTIVE,
            SpecialSeedsOutcome::ConflictingReplay => {
                error!(order = %order.id, "order id was committed under different terms");
                return Ok(Settlement::Held);
            }
        };
        Ok(self.reject(&order, code).await?)
    }

    async fn fulfil(&self, order: &IssuerOrder, months: u32) -> Result<Settlement, WorkerFailure> {
        let attributes = &order.attributes;
        let confirmation = IssuerConfirmation {
            issuer_reference: issuer_reference(&order.id),
            amount_minor: attributes.amount_minor,
            denomination: attributes.denomination.clone(),
            recipient_subject: attributes.recipient_subject.clone(),
            term_months: months,
        };
        self.market.fulfil(&order.id, &confirmation).await?;
        Ok(Settlement::Fulfilled)
    }

    async fn reject(
        &self,
        order: &IssuerOrder,
        code: &'static str,
    ) -> Result<Settlement, WorkerFailure> {
        self.market.reject(&order.id, code).await?;
        Ok(Settlement::Rejected(code))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AisSettleError {
    /// The permit is not one the pinned authority issued for this checkout.
    #[error(transparent)]
    Permit(#[from] crate::aiaiaiai_sign_in::SignInError),
    /// AIS's signing keys could not be read, so no permit can be checked.
    #[error("AIS signing keys are unavailable")]
    KeysUnavailable,
    #[error(transparent)]
    Worker(#[from] WorkerFailure),
}

#[derive(Debug, thiserror::Error)]
pub enum WorkerFailure {
    #[error(transparent)]
    Market(#[from] MarketIssuerError),
    #[error(transparent)]
    Repository(#[from] crate::RepositoryError),
}

/// One issuer operation per Market order: the reference is the order itself.
pub fn issuer_reference(order_id: &str) -> String {
    format!("identity:{order_id}")
}

/// Months of a well-formed Special order, or `None` for anything else. Core
/// decides the SKU's term and the order's structure; the worker adds what only
/// Market's wire carries: the visit binding and the frozen term policy.
fn valid_terms(attributes: &IssuerOrderAttributes) -> Option<u32> {
    let months = special_seeds_term_months(&SpecialSeedsOrder {
        sku: &attributes.sku,
        issuer: &attributes.issuer,
        denomination: &attributes.denomination,
        status: &attributes.status,
        price_id: attributes.price_id,
        amount_minor: attributes.amount_minor,
    })?;
    let term = attributes.term.as_ref()?;
    let ok = matches!(
        attributes.link_provider.as_str(),
        VISIT_PROVIDER | TELEGRAM_PROVIDER
    ) && term.policy == TERM_POLICY
        && term.months == months;
    ok.then_some(months)
}

/// Configuration read once at start-up.
#[derive(Clone)]
pub struct MarketIssuerConfig {
    pub base_url: url::Url,
    token: String,
    pub poll_interval: Duration,
}

impl std::fmt::Debug for MarketIssuerConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MarketIssuerConfig")
            .field("base_url", &self.base_url.as_str())
            .field("poll_interval", &self.poll_interval)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum MarketIssuerConfigError {
    #[error("MARKET_ISSUER_WORKER needs NILX_BROWSER_HANDOFF_TOKEN of at least 32 bytes")]
    WeakHandoffSecret,
    #[error("MARKET_ISSUER_URL must be an https URL without credentials, query or fragment")]
    InvalidUrl,
}

impl MarketIssuerConfig {
    /// Market derives the same issuer credential from the shared handoff
    /// secret (`ENABLE_NILX_SEEDS_CHECKOUT` in 0xda-market/core): lowercase
    /// hex HMAC-SHA256 of `nilx-market-issuer-v1`. No second secret travels.
    pub fn new(
        handoff_secret: &str,
        base_url: Option<&str>,
    ) -> Result<Self, MarketIssuerConfigError> {
        Self::build(handoff_secret, base_url, false)
    }

    /// The same, for the cross-service end-to-end check only
    /// (`tests/market_e2e.rs`): it also accepts plain `http` to a loopback
    /// Market, which a production build cannot even compile.
    #[cfg(feature = "market-e2e")]
    pub fn loopback_for_e2e(
        handoff_secret: &str,
        base_url: &str,
    ) -> Result<Self, MarketIssuerConfigError> {
        Self::build(handoff_secret, Some(base_url), true)
    }

    fn build(
        handoff_secret: &str,
        base_url: Option<&str>,
        loopback_http: bool,
    ) -> Result<Self, MarketIssuerConfigError> {
        if handoff_secret.len() < 32 {
            return Err(MarketIssuerConfigError::WeakHandoffSecret);
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(handoff_secret.as_bytes())
            .map_err(|_| MarketIssuerConfigError::WeakHandoffSecret)?;
        mac.update(b"nilx-market-issuer-v1");
        let token = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut base_url = url::Url::parse(base_url.unwrap_or(DEFAULT_MARKET_ISSUER_URL))
            .map_err(|_| MarketIssuerConfigError::InvalidUrl)?;
        let loopback = loopback_http
            && base_url.scheme() == "http"
            && matches!(base_url.host_str(), Some("127.0.0.1" | "localhost"));
        if (base_url.scheme() != "https" && !loopback)
            || !base_url.username().is_empty()
            || base_url.password().is_some()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
        {
            return Err(MarketIssuerConfigError::InvalidUrl);
        }
        if !base_url.path().ends_with('/') {
            let path = format!("{}/", base_url.path());
            base_url.set_path(&path);
        }
        Ok(Self {
            base_url,
            token,
            poll_interval: Duration::from_secs(5),
        })
    }

    /// `None` unless `MARKET_ISSUER_WORKER=1`.
    pub fn from_environment() -> Option<Result<Self, MarketIssuerConfigError>> {
        if std::env::var("MARKET_ISSUER_WORKER").ok().as_deref() != Some("1") {
            return None;
        }
        let secret = std::env::var("NILX_BROWSER_HANDOFF_TOKEN").unwrap_or_default();
        let url = std::env::var("MARKET_ISSUER_URL")
            .ok()
            .filter(|value| !value.is_empty());
        Some(Self::new(&secret, url.as_deref()))
    }
}

/// Market's issuer API over HTTPS.
pub struct HttpMarketIssuer {
    client: reqwest::Client,
    config: MarketIssuerConfig,
}

#[derive(Deserialize)]
struct Resource {
    data: IssuerOrder,
}

#[derive(Deserialize)]
struct Collection {
    data: Vec<IssuerOrder>,
    #[serde(default)]
    meta: CollectionMeta,
}

#[derive(Default, Deserialize)]
struct CollectionMeta {
    #[serde(default)]
    next_cursor: Option<String>,
}

impl HttpMarketIssuer {
    pub fn new(config: MarketIssuerConfig) -> Result<Self, MarketIssuerError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| MarketIssuerError::Unavailable)?;
        Ok(Self { client, config })
    }

    fn url(&self, path: &str) -> Result<url::Url, MarketIssuerError> {
        self.config
            .base_url
            .join(path)
            .map_err(|_| MarketIssuerError::Malformed)
    }

    async fn send<T: for<'de> Deserialize<'de>>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, MarketIssuerError> {
        let response = request
            .bearer_auth(&self.config.token)
            .send()
            .await
            .map_err(|_| MarketIssuerError::Unavailable)?;
        let status = response.status();
        if !status.is_success() {
            return Err(MarketIssuerError::Status(status.as_u16()));
        }
        response
            .json()
            .await
            .map_err(|_| MarketIssuerError::Malformed)
    }

    /// A read-only order lookup for authenticated checkout completion.
    pub async fn read_order(&self, id: &str) -> Result<IssuerOrder, MarketIssuerError> {
        let path = Self::order_path(id, "")?;
        let url = self.url(path.trim_end_matches('/'))?;
        let resource: Resource = self.send(self.client.get(url)).await?;
        Ok(resource.data)
    }

    fn order_path(id: &str, action: &str) -> Result<String, MarketIssuerError> {
        if id.is_empty()
            || id.len() > 128
            || matches!(id, "." | "..")
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
        {
            return Err(MarketIssuerError::Malformed);
        }
        Ok(format!("v1/orders/{id}/{action}"))
    }
}

impl MarketIssuerApi for HttpMarketIssuer {
    async fn orders(
        &self,
        status: &str,
        cursor: Option<&str>,
    ) -> Result<IssuerOrderPage, MarketIssuerError> {
        let mut url = self.url("v1/orders")?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("status", status)
                .append_pair("limit", &PAGE_LIMIT.to_string());
            if let Some(cursor) = cursor {
                query.append_pair("cursor", cursor);
            }
        }
        let collection: Collection = self.send(self.client.get(url)).await?;
        Ok(IssuerOrderPage {
            orders: collection.data,
            next_cursor: collection.meta.next_cursor,
        })
    }

    async fn claim(&self, id: &str) -> Result<IssuerOrder, MarketIssuerError> {
        let url = self.url(&Self::order_path(id, "claim")?)?;
        let resource: Resource = self.send(self.client.post(url)).await?;
        Ok(resource.data)
    }

    async fn fulfil(
        &self,
        id: &str,
        confirmation: &IssuerConfirmation,
    ) -> Result<IssuerOrder, MarketIssuerError> {
        let url = self.url(&Self::order_path(id, "fulfil")?)?;
        let resource: Resource = self.send(self.client.post(url).json(confirmation)).await?;
        Ok(resource.data)
    }

    async fn reject(&self, id: &str, code: &str) -> Result<IssuerOrder, MarketIssuerError> {
        let url = self.url(&Self::order_path(id, "reject")?)?;
        let resource: Resource = self
            .send(
                self.client
                    .post(url)
                    .json(&serde_json::json!({ "code": code })),
            )
            .await?;
        Ok(resource.data)
    }
}

/// Polls until the process ends. A failing tick backs off up to a minute.
pub async fn run_market_issuer_worker<M: MarketIssuerApi>(
    worker: MarketIssuerWorker<M>,
    interval: Duration,
) {
    let mut delay = interval;
    loop {
        match worker.tick().await {
            Ok(()) => delay = interval,
            Err(failure) => {
                warn!(%failure, "market issuer tick failed");
                delay = (delay * 2).min(Duration::from_secs(60));
            }
        }
        tokio::time::sleep(delay).await;
    }
}

/// Wall clock in milliseconds; a clock before 1970 reads as 0.
pub fn system_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::Mutex};

    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;
    use crate::PubDress;

    const DAY: u64 = 86_400_000;
    // 2026-10-29T14:05:00.123Z
    const CREATED_MS: u64 = 1_793_282_700_123;
    const NOW_MS: u64 = CREATED_MS + 60_000;
    const VISIT: &str = "vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv";

    #[test]
    fn credential_matches_the_market_derivation() {
        let config = MarketIssuerConfig::new(&"h".repeat(32), None).expect("config");
        // OpenSSL::HMAC.hexdigest("SHA256", "h" * 32, "nilx-market-issuer-v1")
        assert_eq!(
            config.token,
            "f4e75f5ae9bdca0bb7774cc05d520ebb036d2b1981dacda17ae68de0d988216c"
        );
        assert_eq!(
            config.base_url.as_str(),
            "https://0xda-market.nilx.one/issuer/"
        );
        assert!(!format!("{config:?}").contains(&config.token));
        assert_eq!(
            MarketIssuerConfig::new("short", None).unwrap_err(),
            MarketIssuerConfigError::WeakHandoffSecret
        );
        for url in [
            "http://market.example/issuer",
            "https://user@market.example/",
            "https://market.example/?a=1",
        ] {
            assert_eq!(
                MarketIssuerConfig::new(&"h".repeat(32), Some(url)).unwrap_err(),
                MarketIssuerConfigError::InvalidUrl
            );
        }
    }

    #[derive(Default)]
    struct FakeMarket {
        orders: Mutex<HashMap<String, IssuerOrder>>,
        confirmations: Mutex<Vec<IssuerConfirmation>>,
        rejections: Mutex<Vec<String>>,
        expire_on_claim: Mutex<bool>,
        lose_next_fulfil: Mutex<bool>,
        /// Page size of the fake queue; `None` returns everything at once.
        page_size: Mutex<Option<usize>>,
    }

    impl FakeMarket {
        fn status(&self, id: &str) -> String {
            self.orders.lock().unwrap()[id].attributes.status.clone()
        }
        fn set_status(&self, id: &str, status: &str) -> IssuerOrder {
            let mut orders = self.orders.lock().unwrap();
            let order = orders.get_mut(id).expect("order");
            order.attributes.status = status.to_owned();
            order.clone()
        }
    }

    impl MarketIssuerApi for &FakeMarket {
        async fn orders(
            &self,
            status: &str,
            cursor: Option<&str>,
        ) -> Result<IssuerOrderPage, MarketIssuerError> {
            let orders = self.orders.lock().unwrap();
            let mut queue: Vec<_> = orders
                .values()
                .filter(|o| o.attributes.status == status)
                .filter(|o| cursor.is_none_or(|after| o.id.as_str() > after))
                .cloned()
                .collect();
            queue.sort_by(|a, b| a.id.cmp(&b.id));
            let size = self.page_size.lock().unwrap().unwrap_or(queue.len());
            let more = queue.len() > size;
            queue.truncate(size);
            let next_cursor = more.then(|| queue.last().map(|o| o.id.clone())).flatten();
            Ok(IssuerOrderPage {
                orders: queue,
                next_cursor,
            })
        }
        async fn claim(&self, id: &str) -> Result<IssuerOrder, MarketIssuerError> {
            if *self.expire_on_claim.lock().unwrap() {
                return Ok(self.set_status(id, "rejected"));
            }
            Ok(self.set_status(id, "processing"))
        }
        async fn fulfil(
            &self,
            id: &str,
            confirmation: &IssuerConfirmation,
        ) -> Result<IssuerOrder, MarketIssuerError> {
            self.confirmations
                .lock()
                .unwrap()
                .push(confirmation.clone());
            if std::mem::take(&mut *self.lose_next_fulfil.lock().unwrap()) {
                return Err(MarketIssuerError::Unavailable);
            }
            Ok(self.set_status(id, "fulfilled"))
        }
        async fn reject(&self, id: &str, code: &str) -> Result<IssuerOrder, MarketIssuerError> {
            self.rejections.lock().unwrap().push(code.to_owned());
            // A stuck order's decision never reaches Market: it stays processing.
            if id.starts_with("a-stuck-") {
                return Err(MarketIssuerError::Unavailable);
            }
            Ok(self.set_status(id, "rejected"))
        }
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        url: String,
        repository: IdentityRepository,
        pool: sqlx::SqlitePool,
        owner: PubDress,
        market: FakeMarket,
    }

    async fn fixture(balance: i64) -> Fixture {
        let directory = tempfile::tempdir().expect("directory");
        let url = format!(
            "sqlite://{}",
            directory.path().join("identity.db").display()
        );
        let repository = IdentityRepository::connect(&url).await.expect("repository");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("fixture pool");
        let owner: PubDress = "0x0sky".parse().expect("owner");
        sqlx::query(
            "INSERT INTO identities(pub_dress, identity_kind, created_at) VALUES (?, 'human', 1)",
        )
        .bind(owner.as_str())
        .execute(&pool)
        .await
        .expect("identity");
        sqlx::query(
            "INSERT INTO native_sessions (token_hash, pub_dress, expires_at, created_at, active) \
             VALUES (?, ?, 2000000000, 1, 1)",
        )
        .bind(vec![9_u8; 32])
        .bind(owner.as_str())
        .execute(&pool)
        .await
        .expect("session");
        // Test-only funding; production credits come from verified sources only.
        sqlx::query("INSERT INTO bond_seeds(owner_pub_dress, balance) VALUES (?, ?)")
            .bind(owner.as_str())
            .bind(balance)
            .execute(&pool)
            .await
            .expect("balance");
        // A Bond whose starter credit was issued earlier: the balance is exact.
        repository
            .mark_starter_seeds_issued_for_test(owner.as_str())
            .await
            .expect("spent starter");
        repository
            .create_market_visit(
                VISIT,
                &owner,
                &[9; 32],
                CREATED_MS - 1000,
                CREATED_MS + 3_600_000,
            )
            .await
            .expect("visit");
        let market = FakeMarket::default();
        market
            .orders
            .lock()
            .unwrap()
            .insert("order-0001".to_owned(), order("order-0001"));
        Fixture {
            _directory: directory,
            url,
            repository,
            pool,
            owner,
            market,
        }
    }

    fn order(id: &str) -> IssuerOrder {
        IssuerOrder {
            id: id.to_owned(),
            attributes: IssuerOrderAttributes {
                sku: "0x1_special_1m".to_owned(),
                denomination: "seeds".to_owned(),
                issuer: "0x1".to_owned(),
                amount_minor: 640,
                price_id: 7,
                recipient_subject: "0x0sky".to_owned(),
                link_provider: "nilx_visit".to_owned(),
                link_provider_user_id: VISIT.to_owned(),
                status: "pending".to_owned(),
                created_at: "2026-10-29T14:05:00.123000Z".to_owned(),
                term: Some(IssuerOrderTerm {
                    months: 1,
                    policy: TERM_POLICY.to_owned(),
                }),
            },
        }
    }

    fn worker(fixture: &Fixture, now_ms: u64) -> MarketIssuerWorker<&FakeMarket> {
        MarketIssuerWorker::new(
            fixture.repository.clone(),
            &fixture.market,
            Arc::new(move || now_ms),
        )
    }

    async fn balance(fixture: &Fixture) -> u64 {
        fixture
            .repository
            .read_seeds_balance(&fixture.owner)
            .await
            .expect("balance")
    }

    #[tokio::test]
    async fn a_pending_order_is_debited_granted_and_confirmed_once() {
        let fixture = fixture(1000).await;
        worker(&fixture, NOW_MS).tick().await.expect("tick");
        assert_eq!(fixture.market.status("order-0001"), "fulfilled");
        assert_eq!(balance(&fixture).await, 360);
        assert_eq!(
            fixture.market.confirmations.lock().unwrap().as_slice(),
            [IssuerConfirmation {
                issuer_reference: "identity:order-0001".to_owned(),
                amount_minor: 640,
                denomination: "seeds".to_owned(),
                recipient_subject: "0x0sky".to_owned(),
                term_months: 1,
            }]
        );
        let receipt = fixture
            .repository
            .find_special_seeds_receipt("order-0001")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.duration_ms, 31 * DAY);
        let clock = fixture
            .repository
            .read_subscription_clock(&fixture.owner, NOW_MS)
            .await
            .expect("clock");
        assert!(serde_json::to_string(&clock).unwrap().contains("special"));
        worker(&fixture, NOW_MS).tick().await.expect("idle tick");
        assert_eq!(balance(&fixture).await, 360);
    }

    #[tokio::test]
    async fn a_bond_without_any_wallet_buys_special_with_its_starter_seeds() {
        let fixture = fixture(0).await;
        sqlx::query("DELETE FROM bond_seed_credits")
            .execute(&fixture.pool)
            .await
            .expect("fresh");
        sqlx::query("DELETE FROM bond_seeds")
            .execute(&fixture.pool)
            .await
            .expect("fresh");
        worker(&fixture, NOW_MS).tick().await.expect("tick");
        assert_eq!(fixture.market.status("order-0001"), "fulfilled");
        assert_eq!(balance(&fixture).await, 10_000 - 640);
    }

    #[tokio::test]
    async fn a_lost_confirmation_is_repeated_without_a_second_debit_even_after_the_visit() {
        let fixture = fixture(1000).await;
        *fixture.market.lose_next_fulfil.lock().unwrap() = true;
        worker(&fixture, NOW_MS).tick().await.expect("tick");
        assert_eq!(fixture.market.status("order-0001"), "processing");
        assert_eq!(balance(&fixture).await, 360);

        // Recovery after the visit's spend window still only confirms.
        worker(&fixture, NOW_MS + 7 * DAY)
            .tick()
            .await
            .expect("recovery");
        assert_eq!(fixture.market.status("order-0001"), "fulfilled");
        assert_eq!(balance(&fixture).await, 360);
        let confirmations = fixture.market.confirmations.lock().unwrap();
        assert_eq!(confirmations.len(), 2);
        assert_eq!(confirmations[0], confirmations[1]);
        assert!(fixture.market.rejections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn refusals_reject_without_debiting() {
        type Setup = fn(&mut IssuerOrder);
        let cases: [(&str, i64, u64, Setup); 6] = [
            (rejection::INSUFFICIENT_SEEDS, 639, NOW_MS, |_| {}),
            (
                rejection::VISIT_EXPIRED,
                1000,
                CREATED_MS + 3_600_000,
                |_| {},
            ),
            (rejection::VISIT_UNKNOWN, 1000, NOW_MS, |o| {
                o.attributes.link_provider_user_id = "w".repeat(43)
            }),
            (rejection::RECIPIENT_MISMATCH, 1000, NOW_MS, |o| {
                o.attributes.recipient_subject = "0xother".to_owned()
            }),
            (rejection::INVALID_TERMS, 1000, NOW_MS, |o| {
                o.attributes.term.as_mut().unwrap().months = 3
            }),
            (rejection::INVALID_TERMS, 1000, NOW_MS, |o| {
                o.attributes.sku = "0x1_exclusive_1m".to_owned()
            }),
        ];
        for (code, funds, now_ms, setup) in cases {
            let fixture = fixture(funds).await;
            setup(
                fixture
                    .market
                    .orders
                    .lock()
                    .unwrap()
                    .get_mut("order-0001")
                    .unwrap(),
            );
            worker(&fixture, now_ms).tick().await.expect("tick");
            assert_eq!(
                fixture.market.rejections.lock().unwrap().as_slice(),
                [code.to_owned()],
                "{code}"
            );
            assert_eq!(
                balance(&fixture).await,
                u64::try_from(funds).unwrap(),
                "{code}"
            );
            assert!(
                fixture
                    .repository
                    .find_special_seeds_receipt("order-0001")
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    const AIS_ISSUER_FOR_TEST: &str = "https://auth.aiaiaiai.org";
    const AIS_PRODUCT_FOR_TEST: &str = "0xda-market";

    /// The fixture's Bond as an AIS person: a profile bound to the Bond, the
    /// Telegram account `123456789` linked to it, and AIS's signing key.
    struct AisBuyer {
        signer: ed25519_dalek::SigningKey,
        keys: crate::aiaiaiai_sign_in::JsonWebKeySet,
        subject: String,
    }

    async fn ais_buyer(fixture: &Fixture) -> AisBuyer {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let product = crate::public_info::PublicInfoRepository::connect(&fixture.url)
            .await
            .expect("product store");
        crate::public_info::LegacyBondMigrationRepository::prepare(product)
            .await
            .expect("migration store");
        // The fixture's Market order uses a fixed historical timestamp.
        sqlx::query("UPDATE bond_address_periods SET from_ms = ? WHERE pub_dress = ?")
            .bind(i64::try_from(CREATED_MS - 1).unwrap())
            .bind(fixture.owner.as_str())
            .execute(&fixture.pool)
            .await
            .expect("fixture address history");
        let subject = URL_SAFE_NO_PAD.encode([4_u8; 32]);
        for (sql, bind) in [
            (
                "INSERT INTO public_profiles (issuer, subject, last_auth_time) VALUES (?, ?, 1)",
                true,
            ),
            (
                "INSERT INTO legacy_bond_keys (legacy_pub_dress) VALUES ('0x0sky')",
                false,
            ),
        ] {
            let mut query = sqlx::query(sql);
            if bind {
                query = query.bind(AIS_ISSUER_FOR_TEST).bind(&subject);
            }
            query.execute(&fixture.pool).await.expect(sql);
        }
        sqlx::query(
            "INSERT INTO legacy_bond_bindings (bond_id, profile_id, linked_at) \
             SELECT k.bond_id, p.profile_id, 2 FROM legacy_bond_keys k CROSS JOIN public_profiles p",
        )
        .execute(&fixture.pool)
        .await
        .expect("bond binding");
        sqlx::query(
            "INSERT INTO identity_providers(provider, provider_subject, pub_dress) \
             VALUES ('telegram', '123456789', ?)",
        )
        .bind(fixture.owner.as_str())
        .execute(&fixture.pool)
        .await
        .expect("telegram link");
        let signer = ed25519_dalek::SigningKey::from_bytes(&[8_u8; 32]);
        let keys = serde_json::from_value(serde_json::json!({
            "keys": [{
                "kty": "OKP", "crv": "Ed25519", "kid": "ais",
                "x": URL_SAFE_NO_PAD.encode(signer.verifying_key().as_bytes())
            }]
        }))
        .expect("keys");
        AisBuyer {
            signer,
            keys,
            subject,
        }
    }

    /// A permit for `order-0001`'s confirmed terms unless `price_id` or `sub` say otherwise.
    fn permit(buyer: &AisBuyer, now_ms: u64, price_id: u64, sub: &str) -> String {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use ed25519_dalek::Signer as _;
        let iat = now_ms / 1000 - 10;
        let claims = serde_json::json!({
            "iss": AIS_ISSUER_FOR_TEST, "aud": "0x1", "azp": AIS_PRODUCT_FOR_TEST, "sub": sub,
            "purpose": "telegram.special.purchase", "order_id": "order-0001",
            "telegram_id": 123456789, "sku": "0x1_special_1m", "quantity": 1,
            "price_id": price_id, "amount_minor": 640, "denomination": "seeds",
            "iat": iat, "exp": iat + 120
        });
        let head = serde_json::json!({"alg": "EdDSA", "typ": "purchase+jwt", "kid": "ais"});
        let data = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(head.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = buyer.signer.sign(data.as_bytes());
        format!("{data}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
    }

    fn authority(buyer: &AisBuyer) -> PurchaseAuthority<'_> {
        PurchaseAuthority {
            issuer: AIS_ISSUER_FOR_TEST,
            product: AIS_PRODUCT_FOR_TEST,
            keys: &buyer.keys,
        }
    }

    /// Turns the fixture's order into one placed from the Telegram account `123456789`.
    fn telegram_order(fixture: &Fixture) {
        let mut orders = fixture.market.orders.lock().unwrap();
        let attributes = &mut orders.get_mut("order-0001").unwrap().attributes;
        attributes.link_provider = "telegram".to_owned();
        attributes.link_provider_user_id = "123456789".to_owned();
    }

    #[tokio::test]
    async fn the_poller_leaves_a_telegram_order_for_its_permit() {
        let fixture = fixture(1000).await;
        let _buyer = ais_buyer(&fixture).await;
        telegram_order(&fixture);
        worker(&fixture, NOW_MS).tick().await.expect("tick");
        // Not claimed, not debited, not decided: only a permit authorizes it.
        assert_eq!(fixture.market.status("order-0001"), "pending");
        assert_eq!(balance(&fixture).await, 1000);
        assert!(fixture.market.rejections.lock().unwrap().is_empty());
        assert!(fixture.market.confirmations.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_ais_permit_pays_and_confirms_the_telegram_order_once() {
        let fixture = fixture(1000).await;
        let buyer = ais_buyer(&fixture).await;
        telegram_order(&fixture);
        let permit = permit(&buyer, NOW_MS, 7, &buyer.subject);
        let worker = worker(&fixture, NOW_MS);

        let first = worker
            .settle_with_authority(&authority(&buyer), &permit)
            .await;
        assert_eq!(first.expect("first"), Settlement::Fulfilled);
        assert_eq!(fixture.market.status("order-0001"), "fulfilled");
        assert_eq!(balance(&fixture).await, 360);
        assert_eq!(
            fixture.market.confirmations.lock().unwrap()[0].recipient_subject,
            "0x0sky"
        );

        // A repeated submission confirms the same order and debits nothing more.
        let again = worker
            .settle_with_authority(&authority(&buyer), &permit)
            .await;
        assert_eq!(again.expect("again"), Settlement::Fulfilled);
        assert_eq!(balance(&fixture).await, 360);
        assert_eq!(fixture.market.confirmations.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn an_ais_order_keeps_its_recipient_through_renames_and_retries() {
        let fixture = fixture(1000).await;
        let buyer = ais_buyer(&fixture).await;
        telegram_order(&fixture);
        let permit = permit(&buyer, NOW_MS, 7, &buyer.subject);
        let worker = worker(&fixture, NOW_MS);
        let renamed: PubDress = "0x0renamed".parse().unwrap();
        let latest: PubDress = "0x0latest".parse().unwrap();
        fixture
            .repository
            .rename_pub_dress(&fixture.owner, &renamed)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO identities(pub_dress, identity_kind, created_at) VALUES (?, 'human', 1)",
        )
        .bind(fixture.owner.as_str())
        .execute(&fixture.pool)
        .await
        .unwrap();

        assert_eq!(
            worker
                .settle_with_authority(&authority(&buyer), &permit)
                .await
                .unwrap(),
            Settlement::Fulfilled
        );
        assert_eq!(
            fixture
                .repository
                .read_seeds_balance(&renamed)
                .await
                .unwrap(),
            360
        );
        assert_eq!(balance(&fixture).await, 0);
        fixture
            .repository
            .rename_pub_dress(&renamed, &latest)
            .await
            .unwrap();

        assert_eq!(
            worker
                .settle_with_authority(&authority(&buyer), &permit)
                .await
                .unwrap(),
            Settlement::Fulfilled
        );
        assert_eq!(
            fixture
                .repository
                .read_seeds_balance(&latest)
                .await
                .unwrap(),
            360
        );
        assert!(
            fixture
                .repository
                .read_subscription_clock(&latest, NOW_MS)
                .await
                .unwrap()
                .special_remaining_ms
                .get()
                > 0
        );
        {
            let confirmations = fixture.market.confirmations.lock().unwrap();
            assert_eq!(confirmations.len(), 2);
            assert!(
                confirmations
                    .iter()
                    .all(|confirmation| confirmation.recipient_subject == "0x0sky")
            );
        }

        fixture
            .market
            .orders
            .lock()
            .unwrap()
            .get_mut("order-0001")
            .unwrap()
            .attributes
            .recipient_subject = latest.as_str().to_owned();
        assert_eq!(
            worker
                .settle_with_authority(&authority(&buyer), &permit)
                .await
                .unwrap(),
            Settlement::Held
        );
        assert_eq!(fixture.market.confirmations.lock().unwrap().len(), 2);
        assert!(fixture.market.rejections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_ais_order_for_a_different_recipient_is_refused_unpaid() {
        let fixture = fixture(1000).await;
        let buyer = ais_buyer(&fixture).await;
        telegram_order(&fixture);
        fixture
            .market
            .orders
            .lock()
            .unwrap()
            .get_mut("order-0001")
            .unwrap()
            .attributes
            .recipient_subject = "0x1other".to_owned();
        let permit = permit(&buyer, NOW_MS, 7, &buyer.subject);

        let outcome = worker(&fixture, NOW_MS)
            .settle_with_authority(&authority(&buyer), &permit)
            .await
            .expect("settlement");

        assert_eq!(outcome, Settlement::Rejected(rejection::INVALID_TERMS));
        assert_eq!(fixture.market.status("order-0001"), "rejected");
        assert_eq!(balance(&fixture).await, 1000);
        let clock = fixture
            .repository
            .read_subscription_clock(&fixture.owner, NOW_MS)
            .await
            .expect("clock");
        assert_eq!(clock.special_remaining_ms.get(), 0);
        assert!(fixture.market.confirmations.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_ais_permit_that_does_not_match_the_order_or_buyer_is_refused_unpaid() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let fixture = fixture(1000).await;
        let buyer = ais_buyer(&fixture).await;
        telegram_order(&fixture);
        let worker = worker(&fixture, NOW_MS);

        // Another price than Market froze: refused, nothing debited.
        let changed = permit(&buyer, NOW_MS, 8, &buyer.subject);
        let outcome = worker
            .settle_with_authority(&authority(&buyer), &changed)
            .await;
        assert_eq!(
            outcome.expect("changed"),
            Settlement::Rejected(rejection::INVALID_TERMS)
        );
        // A person AIS vouched for who holds no Bond here: refused, nothing debited.
        fixture.market.set_status("order-0001", "pending");
        let stranger = permit(&buyer, NOW_MS, 7, &URL_SAFE_NO_PAD.encode([5_u8; 32]));
        let outcome = worker
            .settle_with_authority(&authority(&buyer), &stranger)
            .await;
        assert_eq!(
            outcome.expect("stranger"),
            Settlement::Rejected(rejection::ACCOUNT_UNLINKED)
        );
        assert_eq!(balance(&fixture).await, 1000);

        // Another issuer's authority never reaches Market at all.
        let other = PurchaseAuthority {
            issuer: "https://ais-other.example",
            ..authority(&buyer)
        };
        let good = permit(&buyer, NOW_MS, 7, &buyer.subject);
        assert!(worker.settle_with_authority(&other, &good).await.is_err());
        assert_eq!(balance(&fixture).await, 1000);
    }

    #[tokio::test]
    async fn the_authority_supplies_ais_keys_and_a_refused_permit_is_not_retried_at_once() {
        let fixture = fixture(1000).await;
        let buyer = ais_buyer(&fixture).await;
        telegram_order(&fixture);
        let ais = AisAuthority::for_origin(AIS_ISSUER_FOR_TEST, AIS_PRODUCT_FOR_TEST)
            .expect("authority")
            .with_keys(buyer.keys.clone());
        let worker = worker(&fixture, NOW_MS);

        let permit = permit(&buyer, NOW_MS, 7, &buyer.subject);
        let paid = worker.settle_ais_permit(&ais, &permit).await;
        assert_eq!(paid.expect("paid"), Settlement::Fulfilled);
        assert_eq!(balance(&fixture).await, 360);

        // Keys fetched a moment ago are not fetched again for a bad permit; AIS is unreachable
        // from here, so a retry would have changed nothing, and the refusal stands.
        let refused = worker.settle_ais_permit(&ais, "a.b.c").await;
        assert!(matches!(refused, Err(AisSettleError::Permit(_))));
    }

    #[tokio::test]
    async fn an_unreachable_ais_leaves_the_order_untouched() {
        let fixture = fixture(1000).await;
        let buyer = ais_buyer(&fixture).await;
        telegram_order(&fixture);
        let ais = AisAuthority::for_origin("http://127.0.0.1:9", AIS_PRODUCT_FOR_TEST)
            .expect("authority");
        let permit = permit(&buyer, NOW_MS, 7, &buyer.subject);
        let outcome = worker(&fixture, NOW_MS)
            .settle_ais_permit(&ais, &permit)
            .await;
        assert!(matches!(outcome, Err(AisSettleError::KeysUnavailable)));
        assert_eq!(fixture.market.status("order-0001"), "pending");
        assert_eq!(balance(&fixture).await, 1000);
    }

    #[tokio::test]
    async fn an_order_for_a_bond_that_holds_special_is_refused_unpaid() {
        let fixture = fixture(5000).await;
        worker(&fixture, NOW_MS).tick().await.expect("first");
        assert_eq!(fixture.market.status("order-0001"), "fulfilled");

        // The Bond holds Special now; a Telegram purchase through AIS is refused.
        let buyer = ais_buyer(&fixture).await;
        telegram_order(&fixture);
        fixture.market.set_status("order-0001", "pending");
        let later = NOW_MS + DAY;
        let permit = permit(&buyer, later, 7, &buyer.subject);
        let outcome = worker(&fixture, later)
            .settle_with_authority(&authority(&buyer), &permit)
            .await;
        assert_eq!(
            outcome.expect("second"),
            Settlement::Rejected(rejection::SPECIAL_ACTIVE)
        );
        assert_eq!(balance(&fixture).await, 4360);
    }

    #[tokio::test]
    async fn a_changed_active_session_cannot_spend() {
        let fixture = fixture(1000).await;
        sqlx::query("UPDATE native_sessions SET active = 0")
            .execute(&fixture.pool)
            .await
            .expect("takeover");
        worker(&fixture, NOW_MS).tick().await.expect("tick");
        assert_eq!(
            fixture.market.rejections.lock().unwrap().as_slice(),
            [rejection::SESSION_CHANGED.to_owned()]
        );
        assert_eq!(balance(&fixture).await, 1000);
    }

    #[tokio::test]
    async fn an_expired_authorization_is_never_settled() {
        let fixture = fixture(1000).await;
        *fixture.market.expire_on_claim.lock().unwrap() = true;
        let outcome = worker(&fixture, NOW_MS)
            .handle(&order("order-0001"))
            .await
            .expect("handle");
        assert_eq!(outcome, Settlement::Skipped);
        assert_eq!(balance(&fixture).await, 1000);
        assert!(fixture.market.confirmations.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_receipt_that_disagrees_with_the_order_is_held_for_an_operator() {
        let fixture = fixture(1000).await;
        worker(&fixture, NOW_MS).tick().await.expect("tick");
        let mut changed = fixture.market.set_status("order-0001", "processing");
        changed.attributes.price_id = 8;
        let outcome = worker(&fixture, NOW_MS)
            .handle(&changed)
            .await
            .expect("handle");
        assert_eq!(outcome, Settlement::Held);
        assert_eq!(balance(&fixture).await, 360);
        assert!(fixture.market.rejections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_paid_order_is_never_rejected_when_its_terms_stop_validating() {
        let fixture = fixture(1000).await;
        *fixture.market.lose_next_fulfil.lock().unwrap() = true;
        worker(&fixture, NOW_MS)
            .tick()
            .await
            .expect("paid, confirmation lost");
        assert_eq!(fixture.market.status("order-0001"), "processing");
        type Drift = fn(&mut IssuerOrder);
        let drifts: [Drift; 3] = [
            |o| o.attributes.term = None,
            |o| o.attributes.link_provider = "other".to_owned(),
            |o| o.attributes.term.as_mut().unwrap().policy = "thirty_days".to_owned(),
        ];
        for drift in drifts {
            let mut drifted = fixture.market.orders.lock().unwrap()["order-0001"].clone();
            drift(&mut drifted);
            let outcome = worker(&fixture, NOW_MS)
                .handle(&drifted)
                .await
                .expect("handle");
            assert_eq!(outcome, Settlement::Held);
        }
        assert!(fixture.market.rejections.lock().unwrap().is_empty());
        assert_eq!(balance(&fixture).await, 360);
        // Once Market's view matches again, the receipt is confirmed.
        worker(&fixture, NOW_MS).tick().await.expect("recovery");
        assert_eq!(fixture.market.status("order-0001"), "fulfilled");
        assert_eq!(balance(&fixture).await, 360);
    }

    #[tokio::test]
    async fn recovery_resumes_past_a_backlog_that_stays_processing() {
        let fixture = fixture(1000).await;
        *fixture.market.page_size.lock().unwrap() = Some(1);
        // A full tick's worth of orders that stay processing (their decision
        // never reaches Market), sorted before the one paid order to recover.
        for index in 0..MAX_PAGES_PER_TICK {
            let mut stuck = order(&format!("a-stuck-{index:02}"));
            stuck.attributes.status = "processing".to_owned();
            stuck.attributes.link_provider_user_id = "w".repeat(43);
            fixture
                .market
                .orders
                .lock()
                .unwrap()
                .insert(stuck.id.clone(), stuck);
        }
        fixture.market.set_status("order-0001", "processing");

        worker(&fixture, NOW_MS).tick().await.expect("first tick");
        assert_eq!(fixture.market.status("order-0001"), "processing");
        assert!(fixture.market.confirmations.lock().unwrap().is_empty());

        // The same worker resumes after the backlog instead of rescanning it.
        let recovering = worker(&fixture, NOW_MS);
        recovering.tick().await.expect("first tick");
        recovering.tick().await.expect("second tick");
        assert_eq!(fixture.market.status("order-0001"), "fulfilled");
        assert_eq!(balance(&fixture).await, 360);
        // At the end of the queue the scan starts over, so the backlog is
        // visited again rather than forgotten.
        let before = fixture.market.rejections.lock().unwrap().len();
        recovering.tick().await.expect("third tick");
        assert!(fixture.market.rejections.lock().unwrap().len() > before);
    }
}
