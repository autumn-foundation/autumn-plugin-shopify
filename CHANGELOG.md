# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

## [Unreleased]

## [0.5.0] - 2026-12-16

### Changed

- **Breaking:** Support `autumn-web` 0.12. The plugin now needs `autumn-web`
  0.12. Apps on `autumn-web` 0.11 stay on 0.4.0.

### Added

- The Admin client retries under a verified policy (`policy::decide`,
  proved in `verus/policy.rs`). A throttle retries after its wait. A
  connect error retries with backoff. A 5xx or a lost reply retries a
  query, but never a plain mutation.
- `ShopifyClient::graphql_idempotent` for a mutation with an
  `@idempotent` key, or one with no extra effect on a second run. An
  `IDEMPOTENCY_CONCURRENT_REQUEST` error waits and retries.
- `Error::OutcomeUnknown`: a mutation got a 5xx or lost its reply.
- `RetryPolicy::initial_backoff` and `RetryPolicy::with_initial_backoff`.

### Changed

- **Breaking:** `Error::Throttled` holds `retry_after`. A throttle wait
  longer than `RetryPolicy::max_wait` now stops the call. Before, the
  client cut the wait to `max_wait` and sent the call early.
- A mutation that gets a 5xx gives `Error::OutcomeUnknown`, not
  `Error::ShopifyApi`.
- `Error::ShopifyApi` shows the status only in `Display`. The body stays
  in the field.
- `max_throttle_retries` also counts retries after connect errors, and
  after a 5xx or a lost reply on a query.

## [0.4.0] - 2026-11-20

### Changed

- **Breaking:** Support `autumn-web` 0.11. The plugin now needs `autumn-web`
  0.11. Apps on `autumn-web` 0.10 stay on 0.3.0.

## [0.3.0] - 2026-11-06

### Changed

- **Breaking:** Support `autumn-web` 0.10. The plugin now needs `autumn-web`
  0.10 and Rust 1.97. Apps on `autumn-web` 0.9 stay on 0.2.0.

## [0.2.0] - 2026-10-31

### Changed

- Support `autumn-web` 0.9. The plugin now needs `autumn-web` 0.9.

### Added

- `ShopifyPlugin`: one-line setup for `autumn-web` 0.8. It declares the
  `[shopify]` section, mounts three `#[public]` routes under `/shopify`,
  declares them for `autumn routes audit`, and declares its `autumn-web`
  contract.
- `POST /shopify/webhooks`: base64 HMAC-SHA256 check on the raw body (401 on
  every topic) and a 5 MiB limit (413). A duplicate guard on
  `X-Shopify-Webhook-Id` has three states: a done id gets 200, an id that
  still runs gets 409, a new id runs the handler. The handler runs in its
  own task, so a dropped request does not stop it. Success marks the claim
  done. A failure or a panic releases it, so that the Shopify retry runs.
  A late owner cannot change a newer claim of the same id.
- Token cleanup on `app/uninstalled` and `shop/redact`. The shop in the
  body must match the header. A late event does not delete the token of a
  later install.
- `VerifiedWebhook` extractor, `webhooks::process`, and
  `WebhookContext::{new, client, json}` for custom routes and handler tests.
- OAuth install: `GET /shopify/auth` and `GET /shopify/auth/callback`.
  Stateless `__Host-` state cookie bound to the shop, query HMAC check (on
  the install request too, when Shopify signs it), anchored shop check,
  expiring offline tokens (`expiring=1`), scope check (`write_x` covers
  `read_x`), and `ShopifyPlugin::on_install`.
- Token refresh in `client_for`: 60 s margin, one refresh per shop at a
  time, in its own task. A 401 deletes the token, but only when the store
  still holds the refused pair. When another replica stored a fresh pair,
  the caller uses it. Other failures keep the token. A failed refresh uses
  the old token while it is valid, with a 10 s back-off.
- `TokenStore` and `DeliveryStore` traits with in-memory defaults.
- `ShopifyClient`: Admin GraphQL, typed `query::<T>()`, `shop_info()`,
  `subscribe_webhook()`. Retries only `THROTTLED` and HTTP 429. Follows no
  redirects.
- `Shopify` extractor with `client()`, `client_for()`, `install_url()`.
  A `"shopify"` health indicator (health only, no retries) in single-store
  mode.
- Config: `[shopify]` keys, `SHOPIFY_*` variables, `.configure()` closures.
  Secrets only from the environment; a secret key in the file stops the
  startup. Secret rotation with `SHOPIFY_API_SECRET_PREVIOUS`.
- Startup warnings: missing compliance handlers (OAuth on), half-set
  single-store mode, CSRF on without a `/shopify/webhooks` exemption.
- Test helpers: `sign_webhook`, `sign_query`, `ShopifyConfig::from_sources`,
  `ShopifyPlugin::admin_base_url` (loopback hosts only).
- Example: `shop_app`.
