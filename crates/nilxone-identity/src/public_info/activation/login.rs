// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! Hosted login approval (`docs/client-activation.md`, 0x1 Devices and
//! Recovery, "Hosted clients act together"). A new hosted sign-in beside an
//! active hosted session waits until one of them admits it. This is not a
//! device activation: it takes no activation slot, moves no device or epoch,
//! carries no data and has its own hourly limit. It answers on the activation
//! routes, marked `kind = login`.

use nilxone_api::activation::{
    ActivationKind, ActivationRefusal, ActivationRequestView, ActivationRole, ActivationState,
    ActivationStatus, ClientState, REQUESTS_PER_HOUR, RESPOND_SECONDS, is_request_id,
};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

use super::{
    HOUR_SECONDS, Session, Step, deadline, is_frozen, live_session, place, state_with, unsigned,
};

const COLUMNS: &str = "id, issuer, subject, requester_token_hash, requester_label, \
                       requester_place, epoch, status, created_at, deadline";
/// The stored status of a login that was approved. It never leaves Core: the
/// admitted session is simply active.
const ADMITTED: &str = "admitted";

/// What an approver or the asking session does with a login request.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Answer {
    Approve,
    Decline,
    Cancel,
}

pub(super) struct Login {
    id: String,
    issuer: String,
    subject: String,
    requester: String,
    label: String,
    stored_place: String,
    epoch: i64,
    status: String,
    pub(super) created_at: i64,
    deadline: i64,
}

impl Login {
    /// `approver_label` names the client that decides: the caller for an
    /// approver, the active client for the asking session.
    pub(super) fn view(
        &self,
        role: ActivationRole,
        approver_label: &str,
    ) -> Result<ActivationRequestView, sqlx::Error> {
        let status = ActivationStatus::parse(&self.status)
            .ok_or_else(|| sqlx::Error::Protocol("unknown login request status".into()))?;
        Ok(ActivationRequestView {
            kind: ActivationKind::Login,
            id: self.id.clone(),
            role,
            status,
            from_label: approver_label.to_owned(),
            to_label: self.label.clone(),
            to_place: place(&self.stored_place),
            created_at: unsigned(self.created_at)?,
            deadline: status
                .is_open()
                .then(|| unsigned(self.deadline))
                .transpose()?,
            progress: None,
        })
    }
}

fn decode(row: &SqliteRow) -> Result<Login, sqlx::Error> {
    Ok(Login {
        id: row.try_get("id")?,
        issuer: row.try_get("issuer")?,
        subject: row.try_get("subject")?,
        requester: row.try_get("requester_token_hash")?,
        label: row.try_get("requester_label")?,
        stored_place: row.try_get("requester_place")?,
        epoch: row.try_get("epoch")?,
        status: row.try_get("status")?,
        created_at: row.try_get("created_at")?,
        deadline: row.try_get("deadline")?,
    })
}

async fn hosted_is_active(
    connection: &mut SqliteConnection,
    issuer: &str,
    subject: &str,
    now: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM product_sessions WHERE issuer = ? AND subject = ? \
         AND active = 1 AND device = 'hosted' AND expires_at > ?)",
    )
    .bind(issuer)
    .bind(subject)
    .bind(now)
    .fetch_one(&mut *connection)
    .await
}

async fn is_hosted(connection: &mut SqliteConnection, token: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM product_sessions WHERE token_hash = ? AND device = 'hosted')",
    )
    .bind(token)
    .fetch_one(&mut *connection)
    .await
}

/// Whether this inactive session asks for a login approval rather than a
/// device activation: it is hosted, and so is the active client.
pub(super) async fn applies(
    connection: &mut SqliteConnection,
    session: &Session,
    now: i64,
) -> Result<bool, sqlx::Error> {
    Ok(is_hosted(connection, &session.token_hash).await?
        && hosted_is_active(connection, &session.issuer, &session.subject, now).await?)
}

/// Applies what is due on a pending login request. A login nobody answered in
/// time reaches the bot as a missed attempt.
async fn advance(
    connection: &mut SqliteConnection,
    mut login: Login,
    now: i64,
) -> Result<Login, sqlx::Error> {
    if login.status != "pending" {
        return Ok(login);
    }
    let epoch: i64 = sqlx::query_scalar(
        "SELECT session_epoch FROM public_profiles WHERE issuer = ? AND subject = ?",
    )
    .bind(&login.issuer)
    .bind(&login.subject)
    .fetch_one(&mut *connection)
    .await?;
    let requester_is_live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM product_sessions WHERE token_hash = ? AND expires_at > ?)",
    )
    .bind(&login.requester)
    .bind(now)
    .fetch_one(&mut *connection)
    .await?;
    let outcome = if epoch != login.epoch
        || !hosted_is_active(connection, &login.issuer, &login.subject, now).await?
    {
        ActivationStatus::Interrupted
    } else if !requester_is_live || now >= login.deadline {
        ActivationStatus::Expired
    } else {
        return Ok(login);
    };
    set_status(connection, &login.id, outcome.as_str()).await?;
    outcome.as_str().clone_into(&mut login.status);
    if outcome == ActivationStatus::Expired && requester_is_live {
        notify(
            connection,
            &login,
            nilxone_api::bot_notifications::NotificationKind::SignInAttemptMissed,
            login.created_at,
        )
        .await?;
    }
    Ok(login)
}

async fn set_status(
    connection: &mut SqliteConnection,
    id: &str,
    status: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE product_login_requests SET status = ? WHERE id = ? AND status = 'pending'")
        .bind(status)
        .bind(id)
        .execute(&mut *connection)
        .await?;
    Ok(())
}

async fn notify(
    connection: &mut SqliteConnection,
    login: &Login,
    kind: nilxone_api::bot_notifications::NotificationKind,
    at: i64,
) -> Result<(), sqlx::Error> {
    super::super::bot_notifications::enqueue_in(
        connection,
        &login.issuer,
        &login.subject,
        &super::super::NewBotNotification {
            kind,
            rarity: None,
            label: Some(login.label.clone()),
            place: place(&login.stored_place),
            request_id: Some(login.id.clone()),
            dedupe: login.id.clone(),
        },
        at,
    )
    .await?;
    Ok(())
}

async fn latest_of(
    connection: &mut SqliteConnection,
    token_hash: &str,
) -> Result<Option<Login>, sqlx::Error> {
    sqlx::query(&format!(
        "SELECT {COLUMNS} FROM product_login_requests \
         WHERE requester_token_hash = ? \
         ORDER BY created_at DESC, rowid DESC LIMIT 1"
    ))
    .bind(token_hash)
    .fetch_optional(&mut *connection)
    .await?
    .map(|row| decode(&row))
    .transpose()
}

/// The asking session's last login request, as it stands now.
pub(super) async fn own(
    connection: &mut SqliteConnection,
    session: &Session,
    now: i64,
) -> Result<Option<Login>, sqlx::Error> {
    match latest_of(connection, &session.token_hash).await? {
        Some(login) if login.status != ADMITTED => advance(connection, login, now).await.map(Some),
        _ => Ok(None),
    }
}

/// The oldest login request an active hosted session may still answer.
pub(super) async fn waiting_for(
    connection: &mut SqliteConnection,
    session: &Session,
    now: i64,
) -> Result<Option<Login>, sqlx::Error> {
    if !is_hosted(connection, &session.token_hash).await? {
        return Ok(None);
    }
    let rows = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM product_login_requests \
         WHERE issuer = ? AND subject = ? AND status = 'pending' ORDER BY created_at, rowid"
    ))
    .bind(&session.issuer)
    .bind(&session.subject)
    .fetch_all(&mut *connection)
    .await?;
    for row in rows {
        let login = advance(connection, decode(&row)?, now).await?;
        if login.status == "pending" {
            return Ok(Some(login));
        }
    }
    Ok(None)
}

/// Opens a login request for an inactive hosted session; asking again while
/// one is pending changes nothing. No request is made during a freeze: the
/// session asks again, and is approved afresh, once the transfer ended.
pub(super) async fn request(
    connection: &mut SqliteConnection,
    session: &Session,
    now: i64,
) -> Step<()> {
    if own(connection, session, now)
        .await?
        .is_some_and(|login| login.status == "pending")
    {
        return Ok(());
    }
    if is_frozen(connection, &session.issuer, &session.subject, now).await? {
        return Err(ActivationRefusal::ActivationFrozen.into());
    }
    let hour_ago = now.saturating_sub(HOUR_SECONDS);
    sqlx::query(
        "DELETE FROM product_login_requests \
         WHERE issuer = ? AND subject = ? AND status <> 'pending' AND created_at <= ?",
    )
    .bind(&session.issuer)
    .bind(&session.subject)
    .bind(hour_ago)
    .execute(&mut *connection)
    .await?;
    let recent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_login_requests \
         WHERE issuer = ? AND subject = ? AND created_at > ?",
    )
    .bind(&session.issuer)
    .bind(&session.subject)
    .bind(hour_ago)
    .fetch_one(&mut *connection)
    .await?;
    if recent >= i64::from(REQUESTS_PER_HOUR) {
        return Err(ActivationRefusal::RequestLimit.into());
    }
    let row = sqlx::query(&format!(
        "INSERT INTO product_login_requests \
         (id, issuer, subject, requester_token_hash, requester_label, requester_place, epoch, \
          status, created_at, deadline) \
         VALUES (lower(hex(randomblob(16))), ?, ?, ?, ?, ?, ?, 'pending', ?, ?) \
         RETURNING {COLUMNS}"
    ))
    .bind(&session.issuer)
    .bind(&session.subject)
    .bind(&session.token_hash)
    .bind(&session.client_label)
    .bind(&session.client_place)
    .bind(session.epoch)
    .bind(now)
    .bind(deadline(now, RESPOND_SECONDS))
    .fetch_one(&mut *connection)
    .await?;
    // The chat cannot poll: the bot hears it from the queue, but only a chat
    // that is active can answer.
    let chat_may_answer: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM telegram_chat_sessions c \
         JOIN product_sessions s ON s.token_hash = c.token_hash \
         WHERE s.issuer = ? AND s.subject = ? AND s.active = 1 AND s.expires_at > ?)",
    )
    .bind(&session.issuer)
    .bind(&session.subject)
    .bind(now)
    .fetch_one(&mut *connection)
    .await?;
    if chat_may_answer {
        notify(
            connection,
            &decode(&row)?,
            nilxone_api::bot_notifications::NotificationKind::ActivationRequested,
            now,
        )
        .await?;
    }
    Ok(())
}

/// Applies `answer` to the login request `id` and returns the caller's state.
/// `None` when the owner has no login request of that id, so the caller looks
/// for a device activation.
///
/// An approver is answered as active with nothing more to decide, even when
/// another login waits: the next read shows that one. An approved login is not
/// on the wire at all, a declined one is.
pub(super) async fn answer(
    connection: &mut SqliteConnection,
    token_hash: &str,
    id: &str,
    answer: Answer,
    now: i64,
) -> Step<Option<ActivationState>> {
    let session = live_session(connection, token_hash, now).await?;
    if !is_request_id(id) {
        return Ok(None);
    }
    let row = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM product_login_requests \
         WHERE id = ? AND issuer = ? AND subject = ?"
    ))
    .bind(id)
    .bind(&session.issuer)
    .bind(&session.subject)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut login = advance(connection, decode(&row)?, now).await?;
    let asked = login.requester == session.token_hash;
    let allowed = match answer {
        Answer::Cancel => asked,
        Answer::Approve | Answer::Decline => {
            !asked && session.active && is_hosted(connection, &session.token_hash).await?
        }
    };
    if !allowed {
        return Err(ActivationRefusal::RequestNotFound.into());
    }
    match (answer, login.status.as_str()) {
        // A second tap or a replayed call changes nothing.
        (Answer::Approve, ADMITTED)
        | (Answer::Decline, "declined")
        | (Answer::Cancel, "cancelled") => {}
        (Answer::Decline, "pending") => set_status(connection, &login.id, "declined").await?,
        (Answer::Cancel, "pending") => set_status(connection, &login.id, "cancelled").await?,
        (Answer::Approve, "pending") => admit(connection, &login, now).await?,
        _ => return Err(ActivationRefusal::StepRefused.into()),
    }
    let session = live_session(connection, token_hash, now).await?;
    let mut state = state_with(connection, &session, now, None).await?;
    if answer != Answer::Cancel {
        state.state = ClientState::AuthenticatedActive;
        state.may_act = state.state.may_act();
        state.request = None;
        if answer == Answer::Decline {
            "declined".clone_into(&mut login.status);
            state.request = Some(login.view(ActivationRole::Approver, &session.client_label)?);
        }
    }
    Ok(Some(state))
}

/// Activates only the asking session. No device, epoch or other session moves.
async fn admit(connection: &mut SqliteConnection, login: &Login, now: i64) -> Step<()> {
    if is_frozen(connection, &login.issuer, &login.subject, now).await? {
        return Err(ActivationRefusal::ActivationFrozen.into());
    }
    let admitted = sqlx::query(
        "UPDATE product_sessions SET active = 1
         WHERE token_hash = ? AND issuer = ? AND subject = ?
           AND device = 'hosted' AND active = 0 AND expires_at > ?
           AND EXISTS (SELECT 1 FROM public_profiles p
                       WHERE p.issuer = product_sessions.issuer
                         AND p.subject = product_sessions.subject
                         AND p.active_device = 'hosted' AND p.session_epoch = ?)",
    )
    .bind(&login.requester)
    .bind(&login.issuer)
    .bind(&login.subject)
    .bind(now)
    .bind(login.epoch)
    .execute(&mut *connection)
    .await?;
    if admitted.rows_affected() != 1 {
        return Err(ActivationRefusal::StepRefused.into());
    }
    set_status(connection, &login.id, ADMITTED).await?;
    Ok(())
}

/// A transfer the active client agreed to voids every waiting login.
pub(super) async fn interrupt_pending(
    connection: &mut SqliteConnection,
    issuer: &str,
    subject: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE product_login_requests SET status = 'interrupted' \
         WHERE issuer = ? AND subject = ? AND status = 'pending'",
    )
    .bind(issuer)
    .bind(subject)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// The asking session leaving cancels its login request.
pub(super) async fn cancel_of(
    connection: &mut SqliteConnection,
    token_hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE product_login_requests SET status = 'cancelled' \
         WHERE requester_token_hash = ? AND status = 'pending'",
    )
    .bind(token_hash)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Settles the logins nobody answered in time, so the bot hears of them.
pub(super) async fn settle_due(
    connection: &mut SqliteConnection,
    now: i64,
) -> Result<(), sqlx::Error> {
    let due = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM product_login_requests WHERE status = 'pending' AND deadline <= ?"
    ))
    .bind(now)
    .fetch_all(&mut *connection)
    .await?;
    for row in due {
        advance(connection, decode(&row)?, now).await?;
    }
    Ok(())
}
