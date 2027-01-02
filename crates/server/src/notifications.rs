//! Messages to an address a person sets, such as an ntfy topic or a Slack webhook: an alert fired
//! or resolved, or a session waits for an answer. Here are the setting's endpoints; [`message`] is
//! what a message says, and [`outbox`] queues and sends them.

mod message;
mod outbox;
#[cfg(test)]
mod receiver;
#[cfg(test)]
mod stored_tests;

use std::fmt;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use chrono::{DateTime, Utc};
use scry_query::{CompiledQuery, Param, ParamValue, Statement};
use scry_schema::TenantId;
use scry_store::PostgresQueryError;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;
use utoipa::ToSchema;

use crate::api::PathParams;
use crate::caller::Caller;
use crate::problem::FieldError;
use crate::{App, Problem, host};
use axum::extract::rejection::JsonRejection;
use uuid::Uuid;

use self::message::Message;
pub(crate) use self::outbox::{alert_statement, finish_run, spawn};

/// Where messages go. Whoever has it can post to it, so only a send reads it: no answer, error or
/// log line holds it, and its `Debug` never shows it.
#[derive(Clone, Deserialize)]
#[serde(try_from = "String")]
struct Address(Url);

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Address(<redacted>)")
    }
}

/// Text that is no address to post to. It doesn't repeat the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("enter an address that starts with https:// or http://")]
struct InvalidAddressError;

impl TryFrom<String> for Address {
    type Error = InvalidAddressError;

    fn try_from(text: String) -> Result<Self, InvalidAddressError> {
        // URL parsers can otherwise promote a topic in a malformed path to the public host.
        let (scheme, rest) = text.split_once("://").ok_or(InvalidAddressError)?;
        if text.contains(char::is_control) || rest.starts_with(['/', '\\']) || scheme.contains(':')
        {
            return Err(InvalidAddressError);
        }
        Url::parse(&text)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .map(Self)
            .ok_or(InvalidAddressError)
    }
}

impl Address {
    const fn url(&self) -> &Url {
        &self.0
    }

    /// The host alone, which is no secret: a webhook's token and an ntfy topic are in its path.
    fn host(&self) -> &str {
        self.0.host_str().expect("an HTTP address has a host")
    }
}

/// How a message is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = NotificationFormat)]
enum Format {
    /// ntfy's: the text as the body, and the title, priority and link in its headers.
    Ntfy,
    /// Slack incoming webhook.
    Slack,
    /// Discord incoming webhook.
    Discord,
    /// A JSON object with a field for each part of the message, for any other webhook.
    Json,
}

impl Format {
    /// Its stored and wire spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ntfy => "ntfy",
            Self::Slack => "slack",
            Self::Discord => "discord",
            Self::Json => "json",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as=NotificationAlerts)]
enum Alerts {
    None,
    Critical,
    All,
}
impl Alerts {
    const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Critical => "critical",
            Self::All => "all",
        }
    }
}

/// Where scry sends messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct Notifications {
    /// Where another device can open scry. Absent on a loopback-only server.
    #[serde(skip_serializing_if = "Option::is_none")]
    app_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery_error: Option<String>,
    destinations: Vec<NotificationSettings>,
}

/// Where messages go and which are sent. The address itself is never sent back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
struct NotificationSettings {
    destination_id: Uuid,
    /// The address's host.
    host: String,
    /// How a message is sent.
    format: Format,
    name: String,
    alerts: Alerts,
    sends_waits: bool,
    wait_seconds: u32,
    include_question: bool,
    /// The last attempt to send a message there, a test's included; null before the first.
    #[schema(required = true)]
    last_delivery: Option<NotificationDelivery>,
}

/// One attempt to send a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct NotificationDelivery {
    /// When it was sent.
    attempted_at: DateTime<Utc>,
    /// What failed and what to do about it, for a person; null when it arrived.
    #[schema(required = true)]
    error: Option<String>,
}

/// Where to send messages, and which.
// No `Debug`, so no log line can print the address.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewNotificationSettings {
    /// The address to post to, `https` or `http`; null keeps the one saved.
    #[schema(required = true)]
    address: Option<String>,
    /// How a message is sent.
    format: Format,
    name: String,
    alerts: Alerts,
    sends_waits: bool,
    #[serde(default = "default_wait_seconds")]
    wait_seconds: u32,
    #[serde(default)]
    include_question: bool,
}

const fn default_wait_seconds() -> u32 {
    3
}

/// Where to send a test message.
// No `Debug`, so no log line can print the address.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotificationTest {
    #[schema(required = true)]
    destination_id: Option<Uuid>,
    /// The address to post to, `https` or `http`; null for the one saved.
    #[schema(required = true)]
    address: Option<String>,
    /// How the message is sent.
    format: Format,
}

/// A tenant's stored setting.
#[derive(Debug, Deserialize)]
struct StoredSettings {
    destination_id: Uuid,
    app_url: Option<String>,
    address: Address,
    format: Format,
    name: String,
    alerts: Alerts,
    sends_waits: bool,
    wait_seconds: u32,
    include_question: bool,
    saved_at: DateTime<Utc>,
    last_attempted_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

impl From<StoredSettings> for NotificationSettings {
    fn from(stored: StoredSettings) -> Self {
        Self {
            host: stored.address.host().to_owned(),
            format: stored.format,
            name: stored.name,
            alerts: stored.alerts,
            destination_id: stored.destination_id,
            sends_waits: stored.sends_waits,
            wait_seconds: stored.wait_seconds,
            include_question: stored.include_question,
            last_delivery: stored
                .last_attempted_at
                .map(|attempted_at| NotificationDelivery {
                    attempted_at,
                    error: stored.last_error,
                }),
        }
    }
}

/// Where scry sends messages, which it sends, and how the last one went.
#[utoipa::path(
    get,
    path = "/api/v0/notifications",
    tag = "notifications",
    responses(
        (status = 200, description = "The setting", body = Notifications),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn get_notifications(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<Notifications>, Problem> {
    let tenant = app.tenant(caller).await?;
    answer(&app, tenant).await
}

// A JSON rejection can repeat an unknown field or variant, including a pasted secret.
fn body<T>(input: Result<Json<T>, JsonRejection>) -> Result<T, Problem> {
    input.map(|Json(data)| data).map_err(|_| {
        Problem::detailed(
            crate::ProblemKind::InvalidRequest,
            "Check the destination fields.".into(),
        )
    })
}

/// Adds a destination. Nothing from before this save goes to it.
#[utoipa::path(post,path="/api/v0/notifications",tag="notifications",request_body=NewNotificationSettings,
responses((status=200,description="Destinations",body=Notifications),(status=422,description="Invalid destination",body=Problem)))]
pub(crate) async fn add_destination(
    State(app): State<Arc<App>>,
    caller: Caller,
    headers: HeaderMap,
    input: Result<Json<NewNotificationSettings>, JsonRejection>,
) -> Result<Json<Notifications>, Problem> {
    save(&app, caller, None, &headers, body(input)?).await
}

/// Changes a destination, keeping its address unless replaced.
#[utoipa::path(put,path="/api/v0/notifications/{destination_id}",tag="notifications",params(("destination_id"=Uuid,Path)),request_body=NewNotificationSettings,
responses((status=200,description="Destinations",body=Notifications),(status=422,description="Invalid destination",body=Problem)))]
pub(crate) async fn put_notifications(
    State(app): State<Arc<App>>,
    caller: Caller,
    headers: HeaderMap,
    PathParams(id): PathParams<Uuid>,
    input: Result<Json<NewNotificationSettings>, JsonRejection>,
) -> Result<Json<Notifications>, Problem> {
    save(&app, caller, Some(id), &headers, body(input)?).await
}

async fn save(
    app: &App,
    caller: Caller,
    id: Option<Uuid>,
    headers: &HeaderMap,
    new: NewNotificationSettings,
) -> Result<Json<Notifications>, Problem> {
    let tenant = app.tenant(caller).await?;
    if new.include_question {
        caller.require_content_permission()?;
    }
    if new.wait_seconds > 86400 {
        return Err(refused_field(
            "/wait_seconds",
            "Choose a delay of at most 86400 seconds.",
        ));
    }
    let address = new.address.map(parsed_address).transpose()?;
    if id.is_none() && new.alerts == Alerts::None && !new.sends_waits {
        return Err(refused_field(
            "/alerts",
            "Choose alerts, waiting agents or both.",
        ));
    }
    if new.name.chars().count() > 100 || new.name.chars().any(char::is_control) {
        return Err(refused_field(
            "/name",
            "Use up to 100 characters on one line.",
        ));
    }
    let mut params = vec![
        text("format", new.format.as_str()),
        text("alerts", new.alerts.as_str()),
        Param::new("sends_waits", ParamValue::Bool(new.sends_waits)),
        text("app_url", &page_origin(headers).unwrap_or_default()),
        text("address", address.as_ref().map_or("", |a| a.url().as_str())),
        Param::new("now", ParamValue::Instant(now())),
        text("name", new.name.trim()),
        Param::new("delay", ParamValue::Int64(i64::from(new.wait_seconds))),
        Param::new("question", ParamValue::Bool(new.include_question)),
    ];
    let postgres = &app.stores.postgres;
    if let Some(id) = id {
        params.push(text("destination_id", &id.to_string()));
        // Keep separate starting times so adding waits doesn't discard an alert awaiting retry.
        let change=Statement::new(
            "UPDATE notification_settings SET format=$1, alerts=$2, sends_waits=$3,wait_seconds=$8::bigint,include_question=$9,
             app_url=NULLIF($4,''), address=COALESCE(NULLIF($5,''),address), name=$7,
             saved_at=CASE WHEN $5<>'' OR ($3 AND NOT sends_waits)
               OR (alerts='none' AND $2<>'none') OR (alerts='critical' AND $2='all') THEN $6 ELSE saved_at END,
             waits_since=CASE WHEN $5<>'' OR ($3 AND NOT sends_waits) THEN $6 ELSE waits_since END,
             alerts_since=CASE WHEN $5<>'' OR alerts='none' THEN $6 ELSE alerts_since END,
             warnings_since=CASE WHEN $5<>'' OR alerts<>'all' THEN $6 ELSE warnings_since END,
             last_attempted_at=CASE WHEN $5='' THEN last_attempted_at END,
             last_error=CASE WHEN $5='' THEN last_error END
             WHERE destination_id=$10::uuid",params);
        let forget = Statement::new(
            "DELETE FROM notifications WHERE destination_id=$1::uuid AND $2",
            vec![
                text("destination_id", &id.to_string()),
                Param::new("replaced", ParamValue::Bool(address.is_some())),
            ],
        );
        if postgres
            .execute_all(tenant, &[change, forget])
            .await
            .map_err(Problem::internal)?[0]
            == 0
        {
            return Err(no_address());
        }
    } else {
        if address.is_none() {
            return Err(no_address());
        }
        params.push(Param::new("tenant_id", ParamValue::Tenant(tenant)));
        let insert=Statement::new("INSERT INTO notification_settings
            (tenant_id,address,format,alerts,sends_waits,app_url,name,saved_at,waits_since,alerts_since,warnings_since,wait_seconds,include_question)
            VALUES ($10,$5,$1,$2,$3,NULLIF($4,''),$7,$6,$6,$6,$6,$8::bigint,$9)",params);
        postgres
            .execute(tenant, &insert)
            .await
            .map_err(Problem::internal)?;
    }
    app.notify_waits.notify_one();
    answer(app, tenant).await
}

/// A tab reports only the session it has in front. A closed tab's lease expires on its own.
#[derive(Deserialize, ToSchema)]
pub(crate) struct FocusedSession {
    tab_id: Uuid,
    revision: u32,
    #[schema(value_type=Option<String>,required=true)]
    session_id: Option<scry_schema::SessionId>,
}

#[utoipa::path(put,path="/api/v0/notifications/page",tag="notifications",request_body=FocusedSession,
responses((status=204,description="Page updated")))]
pub(crate) async fn session_page(
    State(app): State<Arc<App>>,
    caller: Caller,
    Json(page): Json<FocusedSession>,
) -> Result<StatusCode, Problem> {
    let tenant = app.tenant(caller).await?;
    // A slow heartbeat mustn't put a background tab back in front after a blur.
    let change=Statement::new(
        "INSERT INTO notification_pages (tenant_id,tab_id,session_id,revision,expires_at)
         VALUES ($1,$2::uuid,decode(NULLIF($3,''),'hex'),$4,$5)
         ON CONFLICT (tenant_id,tab_id) DO UPDATE SET session_id=excluded.session_id,
         revision=excluded.revision,expires_at=excluded.expires_at WHERE excluded.revision>notification_pages.revision",
        vec![Param::new("tenant",ParamValue::Tenant(tenant)),text("tab",&page.tab_id.to_string()),
        text("session",&page.session_id.map_or_default(|id|id.to_string())),
        Param::new("revision",ParamValue::Int64(i64::from(page.revision))),Param::new("expires",ParamValue::Instant(now()+chrono::TimeDelta::seconds(9)))]);
    app.stores
        .postgres
        .execute(tenant, &change)
        .await
        .map_err(Problem::internal)?;
    app.notify_waits.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub(crate) struct SnoozeWait {
    #[schema(value_type=String)]
    id: scry_schema::EventId,
    hours: u32,
}

/// Hold this occurrence only. A later question in the same session has a different id.
#[utoipa::path(post,path="/api/v0/notifications/snooze",tag="notifications",request_body=SnoozeWait,
responses((status=204,description="Wait snoozed"),(status=422,description="Unknown duration",body=Problem)))]
pub(crate) async fn snooze_wait(
    State(app): State<Arc<App>>,
    caller: Caller,
    Json(wait): Json<SnoozeWait>,
) -> Result<StatusCode, Problem> {
    if !matches!(wait.hours, 1 | 24) {
        return Err(refused_field("/hours", "Choose one hour or one day."));
    }
    let tenant = app.tenant(caller).await?;
    let at = now();
    outbox::queue_waits(&app, tenant, at)
        .await
        .map_err(Problem::internal)?;
    let hold = Statement::new(
        "UPDATE notifications SET snoozed_until=$2 WHERE kind='wait' AND event_id=$1::uuid AND stopped_at IS NULL AND delivered_at IS NULL",
        vec![
            text("id", &wait.id.to_string()),
            Param::new(
                "until",
                ParamValue::Instant(at + chrono::TimeDelta::hours(i64::from(wait.hours))),
            ),
        ],
    );
    app.stores
        .postgres
        .execute(tenant, &hold)
        .await
        .map_err(Problem::internal)?;
    app.notify_waits.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

/// Removes a destination and all its queued messages.
#[utoipa::path(delete,path="/api/v0/notifications/{destination_id}",tag="notifications",params(("destination_id"=Uuid,Path)),
responses((status=204,description="Removed"),(status=500,description="Write failed",body=Problem)))]
pub(crate) async fn delete_notifications(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(id): PathParams<Uuid>,
) -> Result<StatusCode, Problem> {
    app.stores
        .postgres
        .execute(
            app.tenant(caller).await?,
            &Statement::new(
                "DELETE FROM notification_settings WHERE destination_id=$1::uuid",
                vec![text("destination_id", &id.to_string())],
            ),
        )
        .await
        .map_err(Problem::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends a test message once, to the address saved or to one that isn't yet, and answers whether
/// it arrived.
#[utoipa::path(
    post,
    path = "/api/v0/notifications/test",
    tag = "notifications",
    request_body = NotificationTest,
    responses(
        (status = 200, description = "How the attempt went", body = NotificationDelivery),
        (status = 400, description = "The body isn't JSON of its shape", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The address isn't an HTTP one, or none is saved", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "A query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn test_notifications(
    State(app): State<Arc<App>>,
    caller: Caller,
    headers: HeaderMap,
    input: Result<Json<NotificationTest>, JsonRejection>,
) -> Result<Json<NotificationDelivery>, Problem> {
    let test = body(input)?;
    let given = test.address.map(parsed_address).transpose()?;
    let tenant = app.tenant(caller).await?;
    let (address, saved_at, app_url) = if let Some(address) = given {
        (address, None, page_origin(&headers))
    } else {
        let settings = fetch_settings(&app, tenant)
            .await
            .map_err(Problem::internal)?
            .into_iter()
            .find(|s| Some(s.destination_id) == test.destination_id)
            .ok_or_else(no_address)?;
        (
            settings.address,
            Some((settings.destination_id, settings.saved_at)),
            settings.app_url,
        )
    };
    let app_url = app.serve.origin().await.or(app_url);
    let sent = outbox::send(
        &app.shutdown,
        &Message::test(),
        &address,
        test.format,
        app_url.as_deref(),
        now(),
    )
    .await;
    let attempted_at = now();
    let failure = sent.err();
    if let Some((id, saved_at)) = saved_at {
        let outcome = outbox::outcome_statement(id, saved_at, failure.as_ref(), attempted_at);
        app.stores
            .postgres
            .execute(tenant, &outcome)
            .await
            .map_err(Problem::internal)?;
    }
    Ok(Json(NotificationDelivery {
        attempted_at,
        error: failure.map(|failure| failure.to_string()),
    }))
}

/// `tenant`'s setting as the API answers it.
async fn answer(app: &App, tenant: TenantId) -> Result<Json<Notifications>, Problem> {
    let settings = fetch_settings(app, tenant)
        .await
        .map_err(Problem::internal)?
        .into_iter()
        .map(NotificationSettings::from)
        .collect();
    Ok(Json(Notifications {
        app_url: app.serve.origin().await,
        delivery_error: crate::curl::executable()
            .is_none()
            .then(|| crate::curl::SendError::Missing.to_string()),
        destinations: settings,
    }))
}

/// The tenant's destinations in a stable order.
async fn fetch_settings(
    app: &App,
    tenant: TenantId,
) -> Result<Vec<StoredSettings>, PostgresQueryError> {
    let query = CompiledQuery::new(
        "SELECT destination_id,name,address,format,alerts,sends_waits,wait_seconds,include_question,app_url,saved_at,last_attempted_at,last_error FROM notification_settings ORDER BY destination_id",
        vec![],
    );
    app.stores.postgres.fetch(tenant, &query).await
}

/// The address `given` in a request's `/address`.
fn parsed_address(given: String) -> Result<Address, Problem> {
    given
        .try_into()
        .map_err(|err: InvalidAddressError| refused_field("/address", &err.to_string()))
}

/// The problem of a request that keeps the saved address while none is.
fn no_address() -> Problem {
    refused_field("/address", "enter an address")
}

fn refused_field(field: &str, message: &str) -> Problem {
    Problem::validation(vec![FieldError {
        field: field.to_owned(),
        message: message.to_owned(),
    }])
}

/// Serve is local state, independent of a destination. Share one lookup across a burst of messages.
pub(crate) struct Serve {
    port: Option<u16>,
    cache: tokio::sync::Mutex<Option<Lookup>>,
}

struct Lookup {
    until: DateTime<Utc>,
    origin: Option<String>,
}

impl Serve {
    pub(crate) fn new(port: Option<u16>) -> Self {
        Self {
            port,
            cache: tokio::sync::Mutex::new(None),
        }
    }

    async fn origin(&self) -> Option<String> {
        let port = self.port?;
        let mut cache = self.cache.lock().await;
        if let Some(found) = cache.as_ref()
            && found.until > now()
        {
            return found.origin.clone();
        }
        let origin = crate::tailscale_addresses(port)
            .await
            .into_iter()
            .filter_map(|url| remote_origin(&url))
            .min_by_key(|url| !url.starts_with("https://"));
        *cache = Some(Lookup {
            until: now() + chrono::TimeDelta::minutes(1),
            origin: origin.clone(),
        });
        origin
    }
}

/// Of the hosts this server answers, only a name on the tailnet works on another device.
fn remote_origin(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https") && host::is_on_tailnet(url.host_str()?))
        .then(|| url.origin().ascii_serialization())
}

fn page_origin(headers: &HeaderMap) -> Option<String> {
    remote_origin(headers.get(header::ORIGIN)?.to_str().ok()?)
}

fn text(name: &str, value: &str) -> Param {
    Param::new(name, ParamValue::Text(value.to_owned()))
}

/// The clock messages are saved, queued and sent by.
#[expect(
    clippy::disallowed_methods,
    reason = "what happened before the address was saved isn't sent, and a retry is due at a time"
)]
fn now() -> DateTime<Utc> {
    Utc::now()
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn only_an_http_address_is_one_and_neither_its_debug_nor_its_refusal_repeats_it() {
        for text in [
            "https://ntfy.sh/secret-topic",
            "http://192.168.1.20:8080/secret-topic",
            "https://user:secret-token@ntfy.example.com/topic",
        ] {
            let address = Address::try_from(text.to_owned()).expect("an address");
            assert!(!format!("{address:?}").contains("secret"), "{address:?}");
            assert!(!address.host().contains("secret"), "{}", address.host());
        }
        for text in [
            "",
            "ntfy.sh/secret-topic",
            "file:///etc/secret",
            "ftp://ntfy.sh/secret-topic",
            "https:secret-topic",
            "https:///secret-topic",
            "https://\nsecret-topic",
            "https://",
        ] {
            let err = Address::try_from(text.to_owned()).expect_err(text);
            assert!(!err.to_string().contains("secret"), "{err}");
        }
    }

    #[test]
    fn a_message_links_only_to_a_host_the_api_answers() {
        let origin = |origin: &str| {
            let headers = [(
                header::ORIGIN,
                HeaderValue::from_str(origin).expect("a header"),
            )];
            page_origin(&headers.into_iter().collect())
        };
        let tailnet = ["https://workstation", "example-tailnet", "ts", "net"].join(".");
        assert_eq!(origin(&tailnet).as_deref(), Some(tailnet.as_str()));
        for page in [
            "http://127.0.0.1:4320",
            "http://[::1]:4320",
            "http://scry.localhost",
            "https://attacker.example",
            "http://localhost.attacker.example",
            "null",
        ] {
            assert_eq!(origin(page), None, "{page}");
        }
    }
}
