# NDC Rust SDK Changelog

This changelog documents the changes between release versions.

## [Unreleased]

Changes to be included in the next upcoming release

## [0.9.2]

- Upgrade `ndc-models` and `ndc-test` together from NDC Spec v0.2.12 to v0.2.16. Relational `FirstValue`/`LastValue` now include optional `order_by`, their capabilities use `RelationalOrderedAggregateFunctionCapabilities`, and window expressions/capabilities include `Lag`/`Lead`. Relational query capabilities add optional `disjunct_streaming_error` and the models expose `RelationalQueryStreamError`; this dependency upgrade does not enable the capability or change the SDK's stream error behavior. Connector code constructing or exhaustively matching these types may need updates. The models now use schemars 1.x and smol_str 0.3; the SDK toolchain now uses Rust 1.99.1.
- Fix `NoHttpClient` tracing initialization failures when `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`. The OTLP exporter uses the blocking reqwest client, which is compatible with the batch span processor's background export thread.
- Update vulnerable Rust dependencies, including bytes, h2, OpenSSL, Quinn, rustls, time, Tokio, and the zstd compression stack. Raise direct bytes, Tokio, and anyhow minimum versions to patched releases, and remove the unmaintained rustls-pemfile dependency by dropping the remaining transitive reqwest 0.12 dependency in favor of reqwest 0.13.
- Require `tower-http` 0.6.11+ for response compression. Since 0.6.1 its compression middleware reads compressed output into body chunks of up to 4 KiB instead of ~64-byte chunks. Tiny chunks can reach HTTP/2 clients such as v3-engine as excessive small DATA frames, which close the connection with `GOAWAY(ENHANCE_YOUR_CALM, too_many_data_frames)` on large gzip/zstd responses ([hasura/graphql-engine#10955](https://github.com/hasura/graphql-engine/issues/10955)). A new test checks that compressed responses leave the SDK router in body chunks of at least 1 KiB; HTTP/2 DATA frame sizes on the wire also depend on the server, flow control, and intermediaries, so connector rollout and wire-level validation are separate. Connectors still on SDK 0.8.x (`tower-http` 0.4) need to upgrade.
- Update locked dependencies to their latest compatible releases, including h2 0.4.21, hyper 1.13, axum 0.8.9, reqwest 0.13.5, tower-http 0.6.11, OpenSSL 0.10.82, aws-lc-rs 1.19, rustls-webpki 0.103.17, serde_json 1.0.154, and the zstd 1.6 stack.
- Upgrade OpenTelemetry crates to 0.33 and `tracing-opentelemetry` to 0.34. Replace the deprecated `opentelemetry-zipkin` crate with `opentelemetry-propagator-b3` for B3 header propagation (same multi-header encoding).

## [0.9.1]

- Require rustls-webpki 0.103.16+ for eMudhra intermediate SPKI distrust, including downstream SDK resolutions.
- Require webpki-root-certs 1.0.10+ for the platform verifier's wasm32 bundled-root fallback.

## [0.9.0]

- Added relational query and streaming query endpoints to the Rust SDK, including NDJSON stream responses and optional connector support defaults.
- Update to support v0.2.10 of the NDC Spec. Upgrade axum v0.7, opentelemetry v0.30, and other dependencies.

## [0.8.1]

- Add `DefaultBodyLimit` set to `max_request_size` to match `RequestBodyLimitLayer`.

## [0.8.0]

- `connector_name` and `connector_version` functions added to `Connector` trait which are included in traces.

## [0.7.0]

- Update to support v0.2.4 of the NDC Spec.

## [0.6.0]

**Breaking changes** ([#38](https://github.com/hasura/ndc-sdk-rs/pull/38), [#40](https://github.com/hasura/ndc-sdk-rs/pull/40), [#41](https://github.com/hasura/ndc-sdk-rs/pull/41), [#42](https://github.com/hasura/ndc-sdk-rs/pull/42)):

- Updated to support [v0.2.0 of the NDC Spec](https://hasura.github.io/ndc-spec/specification/changelog.html#020). This is a very large update which adds new features and some breaking changes.
- If the [`X-Hasura-NDC-Version`](https://hasura.github.io/ndc-spec/specification/versioning.html) header is sent, the SDK will validate that the connector supports the incoming request's version and reject it if it does not. If no header is sent, no action is taken.

## [0.5.1] - 2025-08-25

- Cargo audit updates for security vulnerabilities

## [0.5.0] - 2024-10-29

- A default request size limit of 100MB was added. This can be overridden with the `HASURA_MAX_REQUEST_SIZE` environment variable ([#29](https://github.com/hasura/ndc-sdk-rs/pull/29)).
- Connector state is now only initialized on the first request that actually uses it. This means `/capabilities`, `/schema` and `/health` can be used even if state initialization would otherwise fail ([#31](https://github.com/hasura/ndc-sdk-rs/pull/31)).
- Add utilities to [implement PrintSchemaAndCapabilities](https://github.com/hasura/ndc-sdk-rs/pull/34). This splits the sdk into multiple crates to avoid bringing in openssl

## [0.4.0] - 2024-08-30

- update ndc-spec to v0.1.6 by @soupi in <https://github.com/hasura/ndc-sdk-rs/pull/28>

## [0.3.0] - 2024-08-12

- Health checks are now readiness checks; they should not make requests to any external services. We will revisit liveness and connectedness checks in a future release.
- The `/health` endpoint is now unsecured.

## [0.2.2] - 2024-07-30

- listen on all ipv4 and ipv6 interfaces by default (<https://github.com/hasura/ndc-sdk-rs/pull/22>)

## [0.2.1] - 2024-07-11

- Fix dynamic error types not being thread-safe

## [0.2.0] - 2024-07-09

- Update to `ndc-spec` v0.1.5
- Changed `get_capabilities` method in `Connector` trait so that `ndc-spec` version is obtained directly from the `ndc-spec` package instead of requiring the connector to specify it.
