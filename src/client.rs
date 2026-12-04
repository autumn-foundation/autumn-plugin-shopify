//! Admin GraphQL API client.
//!
//! [`ShopifyClient`] posts GraphQL documents to
//! `https://{shop}/admin/api/{version}/graphql.json` with the
//! `X-Shopify-Access-Token` header.
//!
//! # Retries
//!
//! [`crate::policy::decide`] picks the next step after each attempt.
//! `verus/policy.rs` proves its rules:
//!
//! - Shopify does not run a throttled request. The client retries a
//!   `THROTTLED` GraphQL error and an HTTP 429 after the wait that Shopify
//!   asks for, up to [`RetryPolicy::max_retries`]. A wait longer than
//!   [`RetryPolicy::max_wait`] stops the call with [`Error::Throttled`],
//!   which holds the wait.
//! - A connect error retries with backoff. No request left the client.
//! - A 5xx or a lost reply (timeout, reset) retries with backoff only for
//!   a query, or for a mutation that you send with
//!   [`ShopifyClient::graphql_idempotent`]. A plain mutation never goes out
//!   two times: it stops with [`Error::OutcomeUnknown`].
//! - Other failures end the call.
//!
//! A mutation is idempotent when it has an `@idempotent(key: ...)`
//! directive, or when a second run has no extra effect (most updates and
//! deletes). An `IDEMPOTENCY_CONCURRENT_REQUEST` error means that the
//! first send with the same key still runs. The client waits one second
//! and tries again.

use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::error::{Error, Result};
use crate::policy::{self, Outcome, RetryRule, Step};
use crate::types::{ApiVersion, ShopDomain, Topic};

/// Request timeout for Shopify calls.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest error body the client keeps, in chars.
pub(crate) const MAX_ERROR_BODY_CHARS: usize = 500;
/// Header that carries the Admin API access token.
pub const ACCESS_TOKEN_HEADER: &str = "x-shopify-access-token";

/// How the client retries failed calls. See the [module docs](self).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RetryPolicy {
    /// The number of retries after the first try. The client uses at most
    /// `policy::MAX_ATTEMPTS - 1`.
    pub max_retries: u32,
    /// The longest wait before one retry. A longer throttle wait stops the
    /// call.
    pub max_wait: Duration,
    /// The first backoff after a connect error, a 5xx or a lost reply. It
    /// doubles for each retry, up to `max_wait`.
    pub initial_backoff: Duration,
}

impl RetryPolicy {
    /// Make a policy with the default first backoff (500 ms).
    #[must_use]
    pub const fn new(max_retries: u32, max_wait: Duration) -> Self {
        Self {
            max_retries,
            max_wait,
            initial_backoff: Duration::from_millis(500),
        }
    }

    /// Set the first backoff.
    #[must_use]
    pub const fn with_initial_backoff(mut self, initial_backoff: Duration) -> Self {
        self.initial_backoff = initial_backoff;
        self
    }

    /// The rule for [`policy::decide`]. It clamps the attempts to
    /// 1 to [`policy::MAX_ATTEMPTS`].
    fn rule(self) -> RetryRule {
        let max_attempts = if self.max_retries >= policy::MAX_ATTEMPTS {
            policy::MAX_ATTEMPTS
        } else {
            self.max_retries + 1
        };
        RetryRule {
            max_attempts,
            initial_backoff_ms: millis(self.initial_backoff),
            max_wait_ms: millis(self.max_wait),
        }
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::new(3, Duration::from_secs(10))
    }
}

/// The result of one attempt.
enum Attempt {
    /// A full reply.
    Reply {
        status: u16,
        headers: reqwest::header::HeaderMap,
        body: Vec<u8>,
    },
    /// No full reply.
    Failed(reqwest::Error),
}

/// The shop record from [`ShopifyClient::shop_info`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ShopInfo {
    /// The shop name.
    pub name: String,
    /// The `*.myshopify.com` domain.
    pub myshopify_domain: String,
}

/// An Admin GraphQL client for one shop and one token.
///
/// A clone is cheap. `Debug` redacts the token.
#[derive(Clone)]
pub struct ShopifyClient {
    http: reqwest::Client,
    shop: ShopDomain,
    base_url: String,
    api_version: ApiVersion,
    token: String,
    retry: RetryPolicy,
}

impl std::fmt::Debug for ShopifyClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShopifyClient")
            .field("shop", &self.shop)
            .field("base_url", &self.base_url)
            .field("api_version", &self.api_version)
            .field("token", &"<redacted>")
            .field("retry", &self.retry)
            .finish_non_exhaustive()
    }
}

impl ShopifyClient {
    /// Make a client for `shop` with a new HTTP connection pool.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the token is blank, or
    /// [`Error::Http`] when the HTTP client does not build.
    pub fn new(
        shop: ShopDomain,
        api_version: ApiVersion,
        access_token: impl Into<String>,
    ) -> Result<Self> {
        let token = access_token.into();
        if token.trim().is_empty() {
            return Err(Error::Config("the access token is blank".to_owned()));
        }
        Ok(Self::from_parts(http_client()?, shop, api_version, token))
    }

    /// Make a client on a shared HTTP pool.
    pub(crate) fn from_parts(
        http: reqwest::Client,
        shop: ShopDomain,
        api_version: ApiVersion,
        token: String,
    ) -> Self {
        let base_url = format!("https://{shop}");
        Self {
            http,
            shop,
            base_url,
            api_version,
            token,
            retry: RetryPolicy::default(),
        }
    }

    /// Send requests to `base_url` instead of `https://{shop}`. Use it for
    /// a local stub in tests. The requests carry the access token, so use
    /// only a host you trust.
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        base_url
            .into()
            .trim_end_matches('/')
            .clone_into(&mut self.base_url);
        self
    }

    /// Set the retry policy.
    #[must_use]
    pub const fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// The shop this client calls.
    #[must_use]
    pub const fn shop(&self) -> &ShopDomain {
        &self.shop
    }

    /// The API version this client uses.
    #[must_use]
    pub const fn api_version(&self) -> &ApiVersion {
        &self.api_version
    }

    /// The GraphQL endpoint URL.
    #[must_use]
    pub fn endpoint(&self) -> String {
        format!(
            "{}/admin/api/{}/graphql.json",
            self.base_url, self.api_version
        )
    }

    /// Run a GraphQL document and return its `data`.
    ///
    /// A query retries after a 5xx or a lost reply. A mutation does not:
    /// see the [module docs](self). For a mutation that is safe to send
    /// two times, use [`graphql_idempotent`](Self::graphql_idempotent).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] on a transport failure,
    /// [`Error::ShopifyApi`] on a non-success status, [`Error::GraphQl`]
    /// when the response has errors, [`Error::UnexpectedResponse`] when the
    /// body has no `data`, [`Error::Throttled`] when the retries run out or
    /// the wait is too long, and [`Error::OutcomeUnknown`] when a mutation
    /// gets a 5xx or loses its reply.
    pub async fn graphql(
        &self,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.run(query, variables, is_query(query)).await
    }

    /// Run a GraphQL document that is safe to send two times, and return
    /// its `data`.
    ///
    /// Use it for a mutation with an `@idempotent(key: ...)` directive, or
    /// for a mutation that has no extra effect on a second run. The client
    /// then retries it after a 5xx or a lost reply, like a query. Give one
    /// work item the same key on each send.
    ///
    /// # Errors
    ///
    /// See [`graphql`](Self::graphql). It never returns
    /// [`Error::OutcomeUnknown`].
    pub async fn graphql_idempotent(
        &self,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.run(query, variables, true).await
    }

    /// Run a document under the retry policy.
    async fn run(
        &self,
        query: &str,
        variables: serde_json::Value,
        idempotent: bool,
    ) -> Result<serde_json::Value> {
        let payload = serde_json::json!({ "query": query, "variables": variables });
        let rule = self.retry.rule();
        let mut attempt: u32 = 1;
        loop {
            let result = self.attempt(&payload).await;
            let (outcome, wait) = classify(&result);
            match policy::decide(outcome, attempt, idempotent, wait.map(millis), &rule) {
                Step::Retry(wait_ms) => {
                    tracing::debug!(shop = %self.shop, attempt, wait_ms, "shopify call retry");
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                }
                Step::Done | Step::GiveUp => {
                    if policy::outcome_unknown(outcome, idempotent) {
                        let operation = operation_name(query);
                        tracing::warn!(
                            shop = %self.shop,
                            operation = %operation,
                            "shopify mutation has an unknown outcome; not sent again"
                        );
                        return Err(Error::OutcomeUnknown { operation });
                    }
                    return finish(result, attempt - 1, wait);
                }
            }
            attempt += 1;
        }
    }

    /// Send one attempt and read the whole reply.
    async fn attempt(&self, payload: &serde_json::Value) -> Attempt {
        let response = match self
            .http
            .post(self.endpoint())
            .header(ACCESS_TOKEN_HEADER, &self.token)
            .json(payload)
            .send()
            .await
        {
            Ok(response) => response,
            Err(err) => return Attempt::Failed(err),
        };
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        match response.bytes().await {
            Ok(body) => Attempt::Reply {
                status,
                headers,
                body: body.to_vec(),
            },
            Err(err) => Attempt::Failed(err),
        }
    }

    /// Run a GraphQL document and deserialize its `data` into `T`.
    ///
    /// # Errors
    ///
    /// See [`graphql`](Self::graphql). Also returns
    /// [`Error::UnexpectedResponse`] when `data` does not match `T`.
    pub async fn query<T: DeserializeOwned>(
        &self,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<T> {
        let data = self.graphql(query, variables).await?;
        serde_json::from_value(data)
            .map_err(|err| unexpected(&format!("data does not match: {err}")))
    }

    /// Read the shop name and domain. The health check uses it.
    ///
    /// # Errors
    ///
    /// See [`query`](Self::query).
    pub async fn shop_info(&self) -> Result<ShopInfo> {
        #[derive(Deserialize)]
        struct Data {
            shop: ShopInfo,
        }
        let data: Data = self
            .query(
                "query AutumnShopInfo { shop { name myshopifyDomain } }",
                serde_json::json!({}),
            )
            .await?;
        Ok(data.shop)
    }

    /// Subscribe `callback_url` to `topic` (for example `orders/create`)
    /// with `webhookSubscriptionCreate`. Returns the subscription id.
    ///
    /// The compliance topics are not in the GraphQL topic enum. Declare
    /// them in `shopify.app.toml` (`compliance_topics`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidRequest`] for a malformed topic and
    /// [`Error::Config`] for a compliance topic. See also
    /// [`query`](Self::query). Returns [`Error::GraphQl`] with the
    /// `userErrors` messages when Shopify refuses the subscription.
    pub async fn subscribe_webhook(&self, topic: &str, callback_url: &str) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Data {
            webhook_subscription_create: Payload,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Payload {
            webhook_subscription: Option<Subscription>,
            #[serde(default)]
            user_errors: Vec<UserError>,
        }
        #[derive(Deserialize)]
        struct Subscription {
            id: String,
        }
        #[derive(Deserialize)]
        struct UserError {
            message: String,
        }
        let topic = Topic::parse(topic)?;
        if topic.is_compliance() {
            return Err(Error::Config(format!(
                "{topic} is a compliance topic; declare it in shopify.app.toml compliance_topics"
            )));
        }
        let data: Data = self
            .query(
                SUBSCRIBE_MUTATION,
                serde_json::json!({
                    "topic": topic.graphql_enum(),
                    "webhookSubscription": { "uri": callback_url },
                }),
            )
            .await?;
        let payload = data.webhook_subscription_create;
        if !payload.user_errors.is_empty() {
            return Err(Error::GraphQl(
                payload.user_errors.into_iter().map(|e| e.message).collect(),
            ));
        }
        payload
            .webhook_subscription
            .map(|subscription| subscription.id)
            .ok_or_else(|| unexpected("webhookSubscriptionCreate returned no subscription"))
    }
}

/// Build the shared HTTP client: timeout and user agent.
///
/// # Errors
///
/// Returns [`Error::Http`] when the client does not build.
pub(crate) fn http_client() -> Result<reqwest::Client> {
    // No redirects: a redirect would carry the access token or the client
    // secret to another host.
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("autumn-plugin-shopify/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(Error::Http)
}

/// Turn a non-success response into [`Error::ShopifyApi`] with a
/// truncated body.
pub(crate) async fn api_error(response: reqwest::Response) -> Error {
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    Error::ShopifyApi {
        status,
        body: body.chars().take(MAX_ERROR_BODY_CHARS).collect(),
    }
}

/// Classify one attempt for the policy. Returns the outcome and the
/// throttle wait.
fn classify(result: &Attempt) -> (Outcome, Option<Duration>) {
    match result {
        Attempt::Failed(err) if err.is_connect() => (Outcome::NotSent, None),
        Attempt::Failed(_) => (Outcome::MaybeSent, None),
        Attempt::Reply {
            status,
            headers,
            body,
        } => match status {
            429 => (Outcome::RateLimited, Some(retry_after(headers))),
            200..=299 => {
                let wait = serde_json::from_slice::<serde_json::Value>(body)
                    .ok()
                    .and_then(|json| throttle_wait(&json).or_else(|| concurrent_wait(&json)));
                wait.map_or((Outcome::Success, None), |wait| {
                    (Outcome::RateLimited, Some(wait))
                })
            }
            500..=599 => (Outcome::ServerError, None),
            _ => (Outcome::ClientError, None),
        },
    }
}

/// Make the result of the last attempt. `retries` is the number of
/// retries done.
fn finish(result: Attempt, retries: u32, wait: Option<Duration>) -> Result<serde_json::Value> {
    match result {
        Attempt::Failed(err) => Err(Error::Http(err)),
        Attempt::Reply { status, body, .. } => match status {
            429 => Err(Error::Throttled {
                retries,
                retry_after: wait.unwrap_or(DEFAULT_WAIT),
            }),
            200..=299 => {
                let json: serde_json::Value = serde_json::from_slice(&body)
                    .map_err(|_| unexpected("the response is not JSON"))?;
                if let Some(wait) = wait {
                    return Err(Error::Throttled {
                        retries,
                        retry_after: wait,
                    });
                }
                into_data(json)
            }
            _ => Err(Error::ShopifyApi {
                status,
                body: String::from_utf8_lossy(&body)
                    .chars()
                    .take(MAX_ERROR_BODY_CHARS)
                    .collect(),
            }),
        },
    }
}

/// `true` when the document is a query: it starts with `{` or with the
/// `query` keyword. All other documents count as mutations, so a document
/// that the client cannot read never goes out two times.
pub(crate) fn is_query(document: &str) -> bool {
    let rest = skip_ignored(document);
    if rest.starts_with('{') {
        return true;
    }
    rest.strip_prefix("query")
        .is_some_and(|after| !after.starts_with(is_name_char))
}

/// The operation name of a document, for example
/// `AutumnSubscribeWebhook`, or `anonymous`.
pub(crate) fn operation_name(document: &str) -> String {
    let rest = skip_ignored(document);
    let rest = rest
        .strip_prefix("mutation")
        .or_else(|| rest.strip_prefix("query"))
        .unwrap_or("");
    let name: String = skip_ignored(rest)
        .chars()
        .take_while(|c| is_name_char(*c))
        .take(64)
        .collect();
    if name.is_empty() {
        "anonymous".to_owned()
    } else {
        name
    }
}

/// Skip white space, commas, a byte order mark and `#` comments.
fn skip_ignored(mut text: &str) -> &str {
    loop {
        text = text.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == '\u{feff}');
        match text.strip_prefix('#') {
            Some(comment) => text = comment.find('\n').map_or("", |end| &comment[end..]),
            None => return text,
        }
    }
}

/// A char of a GraphQL name.
const fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The wait for an `IDEMPOTENCY_CONCURRENT_REQUEST` error: the first send
/// with the same key still runs. `None` for other answers.
fn concurrent_wait(body: &serde_json::Value) -> Option<Duration> {
    body.get("errors")?
        .as_array()?
        .iter()
        .any(|error| {
            error
                .pointer("/extensions/code")
                .and_then(serde_json::Value::as_str)
                == Some("IDEMPOTENCY_CONCURRENT_REQUEST")
        })
        .then_some(DEFAULT_WAIT)
}

/// A duration in whole ms. It saturates.
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Return `data`, or the `errors` messages.
fn into_data(mut body: serde_json::Value) -> Result<serde_json::Value> {
    if let Some(errors) = body.get("errors").and_then(serde_json::Value::as_array)
        && !errors.is_empty()
    {
        let messages = errors
            .iter()
            .map(|error| {
                error
                    .get("message")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown error")
                    .to_owned()
            })
            .collect();
        return Err(Error::GraphQl(messages));
    }
    match body.get_mut("data").map(serde_json::Value::take) {
        Some(data) if !data.is_null() => Ok(data),
        _ => Err(unexpected("the response has no data")),
    }
}

/// An [`Error::UnexpectedResponse`] for a 200 answer of the wrong shape.
fn unexpected(detail: &str) -> Error {
    Error::UnexpectedResponse(detail.chars().take(MAX_ERROR_BODY_CHARS).collect())
}

/// The wait a `THROTTLED` response asks for, from `extensions.cost`.
///
/// Wait = (requested cost - available points) / restore rate, at least
/// [`MIN_THROTTLE_WAIT`]. One second when the cost data is missing.
/// `None` when the response is not throttled.
pub(crate) fn throttle_wait(body: &serde_json::Value) -> Option<Duration> {
    let throttled = body.get("errors")?.as_array()?.iter().any(|error| {
        error
            .pointer("/extensions/code")
            .and_then(serde_json::Value::as_str)
            == Some("THROTTLED")
    });
    if !throttled {
        return None;
    }
    let cost = body.pointer("/extensions/cost");
    let number = |path: &str| {
        cost.and_then(|c| c.pointer(path))
            .and_then(serde_json::Value::as_f64)
    };
    let wait = match (
        number("/requestedQueryCost"),
        number("/throttleStatus/currentlyAvailable"),
        number("/throttleStatus/restoreRate"),
    ) {
        (Some(requested), Some(available), Some(rate)) if rate > 0.0 => {
            Duration::try_from_secs_f64(((requested - available) / rate).max(0.0))
                .unwrap_or(DEFAULT_WAIT)
                .max(MIN_THROTTLE_WAIT)
        }
        _ => DEFAULT_WAIT,
    };
    Some(wait)
}

/// The wait an HTTP 429 asks for, from `Retry-After` (seconds).
/// One second when the header is missing or bad.
pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<f64>().ok())
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .unwrap_or(DEFAULT_WAIT)
}

/// The wait when Shopify gives no hint. Shopify recommends one second.
const DEFAULT_WAIT: Duration = Duration::from_secs(1);
/// The shortest wait after a throttle.
const MIN_THROTTLE_WAIT: Duration = Duration::from_millis(100);

/// The `webhookSubscriptionCreate` mutation.
const SUBSCRIBE_MUTATION: &str = "mutation AutumnSubscribeWebhook($topic: WebhookSubscriptionTopic!, $webhookSubscription: WebhookSubscriptionInput!) { webhookSubscriptionCreate(topic: $topic, webhookSubscription: $webhookSubscription) { webhookSubscription { id } userErrors { field message } } }";

#[cfg(test)]
mod tests;
