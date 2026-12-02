use std::path::PathBuf;
use std::{io, net};

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, State},
    http::{HeaderValue, Request, StatusCode},
    response::IntoResponse as _,
    routing::{get, post},
    Json,
};
use axum_extra::extract::WithRejection;
use clap::{Parser, Subcommand};
use ndc_sdk_core::schema::{get_capabilities, print_schema_and_capabilities};
use serde_json::json;
use tower_http::{
    limit::RequestBodyLimitLayer, trace::TraceLayer, validate_request::ValidateRequestHeaderLayer,
};

use ndc_models::{
    ExplainResponse, MutationRequest, MutationResponse, QueryRequest, QueryResponse,
    RelationalQuery, RelationalQueryResponse, SchemaResponse,
};

use crate::check_health;
use crate::connector::{Connector, ConnectorSetup, ErrorResponse, Result};
use crate::fetch_metrics::fetch_metrics;
use crate::json_rejection::JsonRejection;
use crate::json_response::JsonResponse;
use crate::state::{init_server_state, ServerState};
use crate::tracing::{init_tracing, make_span, on_response};
use tower_http::compression::CompressionLayer;

#[derive(Parser)]
struct CliArgs {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Subcommand)]
enum Command {
    #[command()]
    Serve(ServeCommand),
    #[command()]
    PrintSchemaAndCapabilities(PrintSchemaAndCapabilitiesCommand),
    #[command()]
    #[cfg(feature = "ndc-test")]
    Test(TestCommand),
    #[command()]
    #[cfg(feature = "ndc-test")]
    Replay(ReplayCommand),
    #[command()]
    #[cfg(feature = "ndc-test")]
    Bench(BenchCommand),
    #[command()]
    CheckHealth(CheckHealthCommand),
}

#[derive(Clone, Parser)]
struct ServeCommand {
    #[arg(long, value_name = "DIRECTORY", env = "HASURA_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
    #[arg(long, value_name = "ENDPOINT", env = "OTEL_EXPORTER_OTLP_ENDPOINT")]
    otlp_endpoint: Option<String>,
    #[arg(
        long,
        value_name = "HOST IP",
        env = "HASURA_CONNECTOR_HOST",
        // listen on "::" defaulting to all IPv4 and IPv6 addresses
        default_value_t = net::IpAddr::V6(net::Ipv6Addr::UNSPECIFIED),
    )]
    host: net::IpAddr,
    #[arg(
        long,
        value_name = "PORT",
        env = "HASURA_CONNECTOR_PORT",
        default_value_t = 8080
    )]
    port: Port,
    #[arg(long, value_name = "TOKEN", env = "HASURA_SERVICE_TOKEN_SECRET")]
    service_token_secret: Option<String>,
    #[arg(long, value_name = "NAME", env = "OTEL_SERVICE_NAME")]
    service_name: Option<String>,
    #[arg(long, value_name = "MAX_REQUEST_SIZE", env = "HASURA_MAX_REQUEST_SIZE")]
    max_request_size: Option<usize>,
}

#[derive(Clone, Parser)]
struct PrintSchemaAndCapabilitiesCommand {
    #[arg(long, value_name = "DIRECTORY", env = "HASURA_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
}

#[derive(Clone, Parser)]
struct TestCommand {
    #[arg(long, value_name = "SEED", env = "SEED")]
    seed: Option<String>,
    #[arg(long, value_name = "DIRECTORY", env = "HASURA_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
    #[arg(long, value_name = "DIRECTORY", env = "HASURA_SNAPSHOTS_DIR")]
    snapshots_dir: Option<PathBuf>,
    #[arg(long, help = "Turn off validations for query responses")]
    no_validate_responses: bool,
}

#[derive(Clone, Parser)]
struct ReplayCommand {
    #[arg(long, value_name = "DIRECTORY", env = "HASURA_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
    #[arg(long, value_name = "DIRECTORY", env = "HASURA_SNAPSHOTS_DIR")]
    snapshots_dir: PathBuf,
    #[arg(long, help = "Turn off validations for query responses")]
    no_validate_responses: bool,
}

#[derive(Clone, Parser)]
struct BenchCommand {
    #[arg(long, value_name = "DIRECTORY", env = "HASURA_CONFIGURATION_DIRECTORY")]
    configuration: PathBuf,
    #[arg(
        long,
        value_name = "COUNT",
        help = "the number of samples to collect per test",
        default_value = "100"
    )]
    samples: u32,
    #[arg(
        long,
        value_name = "TOLERANCE",
        help = "tolerable deviation from previous report, in standard deviations from the mean"
    )]
    tolerance: Option<f64>,
    #[arg(long, value_name = "DIRECTORY", env = "HASURA_SNAPSHOTS_DIR")]
    snapshots_dir: PathBuf,
}

#[derive(Clone, Parser)]
struct CheckHealthCommand {
    #[arg(long, value_name = "HOST")]
    host: Option<String>,
    #[arg(
        long,
        value_name = "PORT",
        env = "HASURA_CONNECTOR_PORT",
        default_value_t = 8080
    )]
    port: Port,
}

type Port = u16;

/// A default main function for a connector.
///
/// The intent is that this function can replace your `main` function
/// entirely, if you implement the [`Connector`] trait:
///
/// ```ignore
/// struct MyConnector { /* ... */ }
///
/// impl Connector for MyConnector { /* ... */ }
///
/// #[tokio::main]
/// async fn main() {
///     default_main::<MyConnector>().await.unwrap()
/// }
/// ```
///
/// This function adopts certain conventions for features which are
/// not described in the [NDC specification](http://hasura.github.io/ndc-spec/).
/// Specifically:
///
/// - It reads configuration as JSON from a file specified on the command line,
/// - It reports traces to an OTLP collector specified on the command line,
/// - Logs are written to stdout
pub async fn default_main<Setup>() -> Result<()>
where
    Setup: ConnectorSetup + Default,
    Setup::Connector: Connector + 'static,
    <Setup::Connector as Connector>::Configuration: Clone,
    <Setup::Connector as Connector>::State: Clone,
{
    default_main_with(Setup::default()).await
}

/// A default main function for a connector, with a non-default setup.
///
/// See [`default_main`] for further details.
pub async fn default_main_with<Setup>(setup: Setup) -> Result<()>
where
    Setup: ConnectorSetup,
    Setup::Connector: Connector + 'static,
    <Setup::Connector as Connector>::Configuration: Clone,
    <Setup::Connector as Connector>::State: Clone,
{
    let CliArgs { command } = CliArgs::parse();

    match command {
        Command::Serve(serve_command) => serve(setup, serve_command).await,
        Command::PrintSchemaAndCapabilities(command) => {
            let mut stdout = io::stdout().lock();
            print_schema_and_capabilities(setup, &command.configuration, &mut stdout).await
        }
        Command::CheckHealth(check_health_command) => check_health(check_health_command).await,
        #[cfg(feature = "ndc-test")]
        Command::Test(test_command) => Ok(ndc_test_commands::test(setup, test_command).await?),
        #[cfg(feature = "ndc-test")]
        Command::Bench(bench_command) => Ok(ndc_test_commands::bench(setup, bench_command).await?),
        #[cfg(feature = "ndc-test")]
        Command::Replay(replay_command) => {
            Ok(ndc_test_commands::replay(setup, replay_command).await?)
        }
    }
}

async fn serve<Setup>(setup: Setup, serve_command: ServeCommand) -> Result<()>
where
    Setup: ConnectorSetup,
    Setup::Connector: Connector + 'static,
    <Setup::Connector as Connector>::Configuration: Clone,
    <Setup::Connector as Connector>::State: Clone,
{
    let trace_provider = init_tracing(
        serve_command.service_name.as_deref(),
        serve_command.otlp_endpoint.as_deref(),
        <Setup::Connector as Connector>::connector_name(),
        <Setup::Connector as Connector>::connector_version(),
    )
    .expect("Unable to initialize tracing");

    let server_state = init_server_state(setup, &serve_command.configuration).await?;

    let router = create_router::<Setup::Connector>(
        server_state,
        serve_command.service_token_secret,
        serve_command.max_request_size,
    );

    let address = net::SocketAddr::new(serve_command.host, serve_command.port);
    println!("Starting server on {address}");

    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("Unable to listen address");

    axum::serve(listener, router.into_make_service())
        .with_graceful_shutdown(async {
            // wait for a SIGINT, i.e. a Ctrl+C from the keyboard
            let sigint = async {
                tokio::signal::ctrl_c()
                    .await
                    .expect("unable to install signal handler");
            };
            // wait for a SIGTERM, i.e. a normal `kill` command
            #[cfg(unix)]
            let sigterm = async {
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("failed to install signal handler")
                    .recv()
                    .await
            };
            // block until either of the above happens
            #[cfg(unix)]
            tokio::select! {
                () = sigint => (),
                _ = sigterm => (),
            }
            #[cfg(windows)]
            tokio::select! {
                _ = sigint => (),
            }

            if let Some(provider) = trace_provider {
                match provider.shutdown() {
                    Ok(()) => println!("Shut down trace provider successfully"),
                    Err(err) => println!("Failed to shut down trace provider: {err:?}"),
                }
            }
        })
        .await
        .map_err(ErrorResponse::from_error)?;

    Ok(())
}

pub fn create_router<C>(
    state: ServerState<C>,
    service_token_secret: Option<String>,
    max_request_size: Option<usize>,
) -> axum::Router<()>
where
    C: Connector + 'static,
    C::Configuration: Clone,
    C::State: Clone,
{
    axum::Router::new()
        .route("/capabilities", get(get_capabilities::<C>))
        .route("/metrics", get(get_metrics::<C>))
        .route("/schema", get(get_schema::<C>))
        .route("/query", post(post_query::<C>))
        .route("/query/explain", post(post_query_explain::<C>))
        .route("/mutation", post(post_mutation::<C>))
        .route("/mutation/explain", post(post_mutation_explain::<C>))
        .route("/query/relational", post(post_query_relational::<C>))
        .route(
            "/query/relational/stream",
            post(post_query_relational_stream::<C>),
        )
        // We want to limit the size of requests to 100MB to prevent various DDoS / SQL overflow
        // vulnerabilities. We use RequestBodyLimit instead of DefaultBodyLimit to include chunked
        // requests, too.
        .layer(RequestBodyLimitLayer::new(
            max_request_size.unwrap_or(100 * 1024 * 1024),
        ))
        .layer(DefaultBodyLimit::max(
            max_request_size.unwrap_or(100 * 1024 * 1024),
        ))
        .layer(ValidateRequestHeaderLayer::custom(auth_handler(
            service_token_secret,
        )))
        .layer(ValidateRequestHeaderLayer::custom(check_version_header))
        .route("/health", get(get_health_readiness::<C>)) // health checks are not authenticated
        .with_state(state)
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(make_span)
                .on_response(on_response)
                .on_failure(|err, _dur, _span: &tracing::Span| {
                    tracing::error!(
                        meta.signal_type = "log",
                        event.domain = "ndc",
                        event.name = "Request failure",
                        name = "Request failure",
                        body = %err,
                        error = true,
                    );
                }),
        )
        // Add compression layer to support zstd and gzip response compression
        // Use fastest compression level (1) based on experiments in crates/cloud/build-artifacts/src/encode.rs
        // which showed level 1 provides good compression with minimal performance impact
        // NOTE: Fastest can't be used here, see: https://github.com/tower-rs/tower-http/issues/590
        .layer(CompressionLayer::new().quality(tower_http::CompressionLevel::Precise(1)))
}

#[allow(clippy::result_large_err)]
fn auth_handler(
    service_token_secret: Option<String>,
) -> impl Fn(&mut Request<Body>) -> std::result::Result<(), axum::response::Response> + Clone {
    let expected_auth_header: Option<HeaderValue> =
        service_token_secret.and_then(|service_token_secret| {
            let expected_bearer = format!("Bearer {service_token_secret}");
            HeaderValue::from_str(&expected_bearer).ok()
        });

    move |request| {
        // Validate the request
        let auth_header = request.headers().get("Authorization");

        // NOTE: The comparison should probably be more permissive to allow for whitespace, etc.
        if auth_header == expected_auth_header.as_ref() {
            return Ok(());
        }

        let message = "Bearer token does not match.".to_string();

        tracing::error!(
            meta.signal_type = "log",
            event.domain = "ndc",
            event.name = "Authorization error",
            name = "Authorization error",
            body = message,
            error = true,
        );
        Err(ErrorResponse::new(
            StatusCode::UNAUTHORIZED,
            "Internal error".into(),
            serde_json::Value::Object(serde_json::Map::from_iter([(
                "cause".into(),
                serde_json::Value::String(message),
            )])),
        )
        .into_response())
    }
}

#[allow(clippy::result_large_err)]
fn check_version_header(
    request: &mut Request<Body>,
) -> std::result::Result<(), axum::response::Response> {
    if let Some(version) = request.headers().get(ndc_models::VERSION_HEADER_NAME) {
        let Ok(version) = version.to_str() else {
            return Err(ErrorResponse::new(
                StatusCode::BAD_REQUEST,
                format!(
                    "Invalid {} header, expected a semver version string",
                    ndc_models::VERSION_HEADER_NAME
                ),
                serde_json::Value::Null,
            )
            .into_response());
        };

        let Ok(wanted_version) = semver::Version::parse(version) else {
            return Err(ErrorResponse::new(
                StatusCode::BAD_REQUEST,
                format!(
                    "Invalid {} header, expected a semver version string",
                    ndc_models::VERSION_HEADER_NAME
                ),
                serde_json::Value::Null,
            )
            .into_response());
        };

        let comparator = semver::Comparator {
            op: semver::Op::Caret,
            major: wanted_version.major,
            minor: Some(wanted_version.minor),
            patch: Some(wanted_version.patch),
            pre: wanted_version.pre,
        };

        if !comparator.matches(&semver::Version::parse(ndc_models::VERSION).unwrap()) {
            return Err(ErrorResponse::new(
                StatusCode::BAD_REQUEST,
                "The connector does not support the requested NDC version".to_owned(),
                json!({
                    "connectorVersion": ndc_models::VERSION_HEADER_NAME,
                    "requestedVersionRange": format!("^{}", version)
                }),
            )
            .into_response());
        }
    }

    Ok(())
}

async fn get_metrics<C: Connector>(State(state): State<ServerState<C>>) -> Result<String> {
    fetch_metrics::<C>(state.configuration(), state.state().await?, state.metrics())
}

async fn get_health_readiness<C: Connector>(State(state): State<ServerState<C>>) -> Result<()> {
    C::get_health_readiness(state.configuration(), state.state().await?).await
}

async fn get_schema<C: Connector>(
    State(state): State<ServerState<C>>,
) -> Result<JsonResponse<SchemaResponse>> {
    C::get_schema(state.configuration()).await
}

async fn post_query_explain<C: Connector>(
    State(state): State<ServerState<C>>,
    WithRejection(Json(request), _): WithRejection<Json<QueryRequest>, JsonRejection>,
) -> Result<JsonResponse<ExplainResponse>> {
    C::query_explain(state.configuration(), state.state().await?, request).await
}

async fn post_mutation_explain<C: Connector>(
    State(state): State<ServerState<C>>,
    WithRejection(Json(request), _): WithRejection<Json<MutationRequest>, JsonRejection>,
) -> Result<JsonResponse<ExplainResponse>> {
    C::mutation_explain(state.configuration(), state.state().await?, request).await
}

async fn post_mutation<C: Connector>(
    State(state): State<ServerState<C>>,
    WithRejection(Json(request), _): WithRejection<Json<MutationRequest>, JsonRejection>,
) -> Result<JsonResponse<MutationResponse>> {
    C::mutation(state.configuration(), state.state().await?, request).await
}

async fn post_query<C: Connector>(
    State(state): State<ServerState<C>>,
    WithRejection(Json(request), _): WithRejection<Json<QueryRequest>, JsonRejection>,
) -> Result<JsonResponse<QueryResponse>> {
    C::query(state.configuration(), state.state().await?, request).await
}

async fn post_query_relational<C: Connector>(
    State(state): State<ServerState<C>>,
    WithRejection(Json(request), _): WithRejection<Json<RelationalQuery>, JsonRejection>,
) -> Result<JsonResponse<RelationalQueryResponse>> {
    C::query_relational(state.configuration(), state.state().await?, request).await
}

async fn post_query_relational_stream<C: Connector>(
    State(state): State<ServerState<C>>,
    WithRejection(Json(request), _): WithRejection<Json<RelationalQuery>, JsonRejection>,
) -> std::result::Result<impl axum::response::IntoResponse, ErrorResponse> {
    use futures_util::StreamExt;

    let span = tracing::Span::current();
    let stream = C::query_relational_stream(state.configuration(), state.state().await?, request)
        .await?
        .map(move |row_result| match row_result {
            Ok(row) => match serde_json::to_vec(&row) {
                Ok(mut json_line) => {
                    json_line.push(b'\n');
                    Ok(json_line)
                }
                Err(err) => {
                    let err = ErrorResponse::from_error(err);
                    tracing::error!(
                        parent: &span,
                        meta.signal_type = "log",
                        event.domain = "ndc",
                        event.name = "Relational stream serialization failure",
                        name = "Relational stream serialization failure",
                        body = %err,
                        error = true,
                    );
                    Err(err)
                }
            },
            Err(err) => {
                tracing::error!(
                    parent: &span,
                    meta.signal_type = "log",
                    event.domain = "ndc",
                    event.name = "Relational stream failure",
                    name = "Relational stream failure",
                    body = %err,
                    error = true,
                );
                Err(err)
            }
        });

    Ok((
        [(
            axum::http::header::CONTENT_TYPE,
            "application/x-ndjson; charset=utf-8",
        )],
        axum::body::Body::from_stream(stream),
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::net::SocketAddr;

    use async_trait::async_trait;
    use futures_util::stream::{self, BoxStream, StreamExt as _};
    use http::StatusCode;
    use prometheus::Registry;
    use serde_json::json;

    use crate::connector::NotSupported;
    use crate::state::ServerState;

    use super::*;

    #[derive(Clone)]
    struct TestSetup<C: Connector> {
        state: C::State,
    }

    #[async_trait]
    impl<C> ConnectorSetup for TestSetup<C>
    where
        C: Connector,
        C::Configuration: Default,
        C::State: Clone,
    {
        type Connector = C;

        async fn parse_configuration(
            &self,
            _configuration_dir: &std::path::Path,
        ) -> Result<<Self::Connector as Connector>::Configuration> {
            Ok(Default::default())
        }

        async fn try_init_state(
            &self,
            _configuration: &<Self::Connector as Connector>::Configuration,
            _metrics: &mut Registry,
        ) -> Result<<Self::Connector as Connector>::State> {
            Ok(self.state.clone())
        }
    }

    #[derive(Clone, Default)]
    struct TestState {
        relational_rows: Vec<Vec<serde_json::Value>>,
        stream_rows: Vec<std::result::Result<Vec<serde_json::Value>, String>>,
    }

    struct DefaultRelationalConnector;

    #[async_trait]
    impl Connector for DefaultRelationalConnector {
        type Configuration = ();
        type State = ();

        fn connector_name() -> &'static str {
            "default-relational"
        }

        fn connector_version() -> &'static str {
            "test"
        }

        fn fetch_metrics(_configuration: &Self::Configuration, _state: &Self::State) -> Result<()> {
            Ok(())
        }

        async fn get_capabilities() -> ndc_models::Capabilities {
            empty_capabilities()
        }

        async fn get_schema(
            _configuration: &Self::Configuration,
        ) -> Result<JsonResponse<SchemaResponse>> {
            Ok(empty_schema().into())
        }

        async fn query_explain(
            _configuration: &Self::Configuration,
            _state: &Self::State,
            _request: QueryRequest,
        ) -> Result<JsonResponse<ExplainResponse>> {
            Err(NotSupported::with_message("query explain not used in test").into())
        }

        async fn mutation_explain(
            _configuration: &Self::Configuration,
            _state: &Self::State,
            _request: MutationRequest,
        ) -> Result<JsonResponse<ExplainResponse>> {
            Err(NotSupported::with_message("mutation explain not used in test").into())
        }

        async fn mutation(
            _configuration: &Self::Configuration,
            _state: &Self::State,
            _request: MutationRequest,
        ) -> Result<JsonResponse<MutationResponse>> {
            Err(NotSupported::with_message("mutation not used in test").into())
        }

        async fn query(
            _configuration: &Self::Configuration,
            _state: &Self::State,
            _request: QueryRequest,
        ) -> Result<JsonResponse<QueryResponse>> {
            Err(NotSupported::with_message("query not used in test").into())
        }
    }

    struct RelationalConnector;

    #[async_trait]
    impl Connector for RelationalConnector {
        type Configuration = ();
        type State = TestState;

        fn connector_name() -> &'static str {
            "relational"
        }

        fn connector_version() -> &'static str {
            "test"
        }

        fn fetch_metrics(_configuration: &Self::Configuration, _state: &Self::State) -> Result<()> {
            Ok(())
        }

        async fn get_capabilities() -> ndc_models::Capabilities {
            empty_capabilities()
        }

        async fn get_schema(
            _configuration: &Self::Configuration,
        ) -> Result<JsonResponse<SchemaResponse>> {
            Ok(empty_schema().into())
        }

        async fn query_explain(
            _configuration: &Self::Configuration,
            _state: &Self::State,
            _request: QueryRequest,
        ) -> Result<JsonResponse<ExplainResponse>> {
            Err(NotSupported::with_message("query explain not used in test").into())
        }

        async fn mutation_explain(
            _configuration: &Self::Configuration,
            _state: &Self::State,
            _request: MutationRequest,
        ) -> Result<JsonResponse<ExplainResponse>> {
            Err(NotSupported::with_message("mutation explain not used in test").into())
        }

        async fn mutation(
            _configuration: &Self::Configuration,
            _state: &Self::State,
            _request: MutationRequest,
        ) -> Result<JsonResponse<MutationResponse>> {
            Err(NotSupported::with_message("mutation not used in test").into())
        }

        async fn query(
            _configuration: &Self::Configuration,
            _state: &Self::State,
            _request: QueryRequest,
        ) -> Result<JsonResponse<QueryResponse>> {
            Err(NotSupported::with_message("query not used in test").into())
        }

        async fn query_relational(
            _configuration: &Self::Configuration,
            state: &Self::State,
            _request: RelationalQuery,
        ) -> Result<JsonResponse<RelationalQueryResponse>> {
            Ok(RelationalQueryResponse {
                rows: state.relational_rows.clone(),
            }
            .into())
        }

        async fn query_relational_stream(
            _configuration: &Self::Configuration,
            state: &Self::State,
            _request: RelationalQuery,
        ) -> Result<BoxStream<'static, Result<Vec<serde_json::Value>>>> {
            let stream = stream::iter(state.stream_rows.clone().into_iter().map(|item| {
                item.map_err(|message| {
                    ErrorResponse::new(StatusCode::BAD_GATEWAY, message, serde_json::Value::Null)
                })
            }))
            .boxed();

            Ok(stream)
        }
    }

    struct TestServer {
        address: SocketAddr,
        client: reqwest::Client,
    }

    impl TestServer {
        async fn new(
            router: axum::Router,
        ) -> std::result::Result<Self, Box<dyn Error + Send + Sync>> {
            let listener =
                tokio::net::TcpListener::bind(SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)))
                    .await?;
            let address = listener.local_addr()?;

            tokio::spawn(async move {
                axum::serve(listener, router.into_make_service())
                    .await
                    .expect("server error");
            });

            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;

            Ok(Self { address, client })
        }

        fn post_json(&self, path: &str, body: &RelationalQuery) -> reqwest::RequestBuilder {
            self.client
                .post(format!("http://{}{}", self.address, path))
                .json(body)
        }
    }

    #[tokio::test]
    async fn relational_query_defaults_to_not_implemented(
    ) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
        let state = ServerState::new(
            (),
            TestSetup::<DefaultRelationalConnector> { state: () },
            Registry::new(),
        );
        let server = TestServer::new(create_router::<DefaultRelationalConnector>(
            state, None, None,
        ))
        .await?;

        let response = server
            .post_json("/query/relational", &sample_relational_query())
            .send()
            .await?;

        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        assert_eq!(
            response.json::<ndc_models::ErrorResponse>().await?,
            ndc_models::ErrorResponse {
                message: "This operation is not supported by this connector".into(),
                details: serde_json::Value::Null,
            }
        );

        Ok(())
    }

    #[tokio::test]
    async fn relational_query_route_returns_connector_response(
    ) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
        let state = ServerState::new(
            (),
            TestSetup::<RelationalConnector> {
                state: TestState {
                    relational_rows: vec![vec![json!(1), json!("two")]],
                    stream_rows: vec![],
                },
            },
            Registry::new(),
        );
        let server =
            TestServer::new(create_router::<RelationalConnector>(state, None, None)).await?;

        let response = server
            .post_json("/query/relational", &sample_relational_query())
            .send()
            .await?;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.json::<RelationalQueryResponse>().await?,
            RelationalQueryResponse {
                rows: vec![vec![json!(1), json!("two")]],
            }
        );

        Ok(())
    }

    #[tokio::test]
    async fn relational_stream_route_returns_ndjson(
    ) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
        let state = ServerState::new(
            (),
            TestSetup::<RelationalConnector> {
                state: TestState {
                    relational_rows: vec![],
                    stream_rows: vec![
                        Ok(vec![json!(1), json!("two")]),
                        Ok(vec![json!(3), json!("four")]),
                    ],
                },
            },
            Registry::new(),
        );
        let server =
            TestServer::new(create_router::<RelationalConnector>(state, None, None)).await?;

        let response = server
            .post_json("/query/relational/stream", &sample_relational_query())
            .send()
            .await?;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .unwrap(),
            "application/x-ndjson; charset=utf-8"
        );
        assert_eq!(response.text().await?, "[1,\"two\"]\n[3,\"four\"]\n");

        Ok(())
    }

    #[tokio::test]
    async fn relational_stream_route_propagates_stream_errors(
    ) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
        let state = ServerState::new(
            (),
            TestSetup::<RelationalConnector> {
                state: TestState {
                    relational_rows: vec![],
                    stream_rows: vec![Ok(vec![json!(1)]), Err("stream failed".into())],
                },
            },
            Registry::new(),
        );
        let server =
            TestServer::new(create_router::<RelationalConnector>(state, None, None)).await?;

        let error = server
            .post_json("/query/relational/stream", &sample_relational_query())
            .send()
            .await
            .expect_err("stream transport should fail once the connector stream errors");
        assert!(error.is_request());

        Ok(())
    }

    /// The compression layer must hand compressed responses to the HTTP server in
    /// large body chunks rather than tiny encoder chunks. Tiny chunks can reach
    /// HTTP/2 clients such as v3-engine as excessive small DATA frames
    /// (hasura/graphql-engine#10955). This checks body chunks at the router
    /// boundary; it does not observe HTTP/2 DATA frames on the wire, whose size
    /// also depends on the HTTP server, flow control, and any intermediaries.
    #[tokio::test]
    async fn compressed_relational_responses_use_large_body_chunks(
    ) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
        use tower::ServiceExt as _;

        const MIN_NON_FINAL_CHUNK_BYTES: usize = 1024;

        let rows = pseudo_random_rows(8_000);
        let make_router = || {
            create_router::<RelationalConnector>(
                ServerState::new(
                    (),
                    TestSetup::<RelationalConnector> {
                        state: TestState {
                            relational_rows: rows.clone(),
                            stream_rows: vec![],
                        },
                    },
                    Registry::new(),
                ),
                None,
                None,
            )
        };

        for encoding in ["zstd", "gzip"] {
            let request = Request::builder()
                .method(http::Method::POST)
                .uri("/query/relational")
                .header(http::header::CONTENT_TYPE, "application/json")
                .header(http::header::ACCEPT_ENCODING, encoding)
                .body(Body::from(serde_json::to_vec(&sample_relational_query())?))?;

            let response = make_router().oneshot(request).await?;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get(http::header::CONTENT_ENCODING)
                    .and_then(|value| value.to_str().ok()),
                Some(encoding)
            );

            let mut chunk_sizes = Vec::new();
            let mut body = response.into_body().into_data_stream();
            while let Some(chunk) = body.next().await {
                chunk_sizes.push(chunk?.len());
            }

            assert!(
                chunk_sizes.len() > 2,
                "{encoding}: expected a multi-chunk compressed body, got {chunk_sizes:?}"
            );
            let (_final_chunk, non_final_chunks) = chunk_sizes
                .split_last()
                .expect("body has at least one chunk");
            assert!(
                non_final_chunks
                    .iter()
                    .all(|&size| size >= MIN_NON_FINAL_CHUNK_BYTES),
                "{encoding}: non-final compressed body chunks must be at least {MIN_NON_FINAL_CHUNK_BYTES} bytes, got {chunk_sizes:?}"
            );
        }

        // The compressed body still round-trips through a decompressing HTTP client.
        let server = TestServer::new(make_router()).await?;
        let response = server
            .post_json("/query/relational", &sample_relational_query())
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.json::<RelationalQueryResponse>().await?,
            RelationalQueryResponse { rows }
        );

        Ok(())
    }

    /// Rows of poorly compressible text, so compressed responses span many chunks.
    fn pseudo_random_rows(count: usize) -> Vec<Vec<serde_json::Value>> {
        use std::fmt::Write as _;

        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        (0..count)
            .map(|index| {
                let mut text = String::with_capacity(64);
                for _ in 0..4 {
                    seed = seed
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    write!(text, "{seed:016x}").expect("writing to a String cannot fail");
                }
                vec![json!(index), json!(text)]
            })
            .collect()
    }

    fn empty_capabilities() -> ndc_models::Capabilities {
        ndc_models::Capabilities {
            relationships: None,
            query: ndc_models::QueryCapabilities {
                variables: None,
                aggregates: None,
                explain: None,
                nested_fields: ndc_models::NestedFieldCapabilities {
                    filter_by: None,
                    order_by: None,
                    aggregates: None,
                    nested_collections: None,
                },
                exists: ndc_models::ExistsCapabilities {
                    nested_collections: None,
                    unrelated: None,
                    named_scopes: None,
                    nested_scalar_collections: None,
                },
            },
            mutation: ndc_models::MutationCapabilities {
                transactional: None,
                explain: None,
            },
            relational_mutation: None,
            relational_query: None,
        }
    }

    fn empty_schema() -> SchemaResponse {
        SchemaResponse {
            collections: vec![],
            functions: vec![],
            procedures: vec![],
            object_types: BTreeMap::new(),
            scalar_types: BTreeMap::new(),
            capabilities: None,
            request_arguments: None,
        }
    }

    fn sample_relational_query() -> RelationalQuery {
        RelationalQuery {
            root_relation: ndc_models::Relation::From {
                collection: "test_collection".into(),
                columns: vec![],
                arguments: BTreeMap::new(),
            },
            request_arguments: None,
        }
    }
}

#[cfg(feature = "ndc-test")]
mod ndc_test_commands {
    use async_trait::async_trait;
    use ndc_test::reporter::{ConsoleReporter, TestResults};
    use prometheus::Registry;
    use std::error::Error;
    use std::path::PathBuf;
    use std::process::exit;

    use crate::json_response::JsonResponse;

    use super::{BenchCommand, Connector, ConnectorSetup};

    struct ConnectorAdapter<C: Connector> {
        configuration: C::Configuration,
        state: C::State,
    }

    #[async_trait(?Send)]
    impl<C: Connector> ndc_test::connector::Connector for ConnectorAdapter<C> {
        async fn get_capabilities(
            &self,
        ) -> Result<ndc_models::CapabilitiesResponse, ndc_test::error::Error> {
            super::get_capabilities::<C>()
                .await
                .into_value::<Box<dyn std::error::Error + Send + Sync>>()
                .map_err(ndc_test::error::Error::OtherError)
        }

        async fn get_schema(&self) -> Result<ndc_models::SchemaResponse, ndc_test::error::Error> {
            Ok(C::get_schema(&self.configuration)
                .await
                .and_then(JsonResponse::into_value)?)
        }

        async fn query(
            &self,
            request: ndc_models::QueryRequest,
        ) -> Result<ndc_models::QueryResponse, ndc_test::error::Error> {
            Ok(C::query(&self.configuration, &self.state, request)
                .await
                .and_then(JsonResponse::into_value)?)
        }

        async fn mutation(
            &self,
            request: ndc_models::MutationRequest,
        ) -> Result<ndc_models::MutationResponse, ndc_test::error::Error> {
            Ok(C::mutation(&self.configuration, &self.state, request)
                .await
                .and_then(JsonResponse::into_value)?)
        }
    }

    pub(super) async fn test<Setup: ConnectorSetup>(
        setup: Setup,
        command: super::TestCommand,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let test_configuration = ndc_test::configuration::TestConfiguration {
            seed: command.seed.map(|s| s.as_bytes().try_into()).transpose()?,
            snapshots_dir: command.snapshots_dir,
            options: ndc_test::configuration::TestOptions {
                validate_responses: !command.no_validate_responses,
                request_arguments: ndc_test::configuration::RequestArguments { query: None },
            },
            gen_config: ndc_test::configuration::TestGenerationConfiguration::default(),
        };

        let connector = make_connector_adapter(setup, command.configuration).await?;
        let mut reporter = (ConsoleReporter::new(), TestResults::default());

        ndc_test::test_connector(&test_configuration, &connector, &mut reporter).await;

        if !reporter.1.failures.is_empty() {
            println!();
            println!("{}", reporter.1.report());

            exit(1)
        }

        Ok(())
    }

    pub(super) async fn replay<Setup: ConnectorSetup>(
        setup: Setup,
        command: super::ReplayCommand,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let connector = make_connector_adapter(setup, command.configuration).await?;
        let options = ndc_test::configuration::TestOptions {
            validate_responses: !command.no_validate_responses,
            request_arguments: ndc_test::configuration::RequestArguments { query: None },
        };
        let mut reporter = (ConsoleReporter::new(), TestResults::default());

        ndc_test::test_snapshots_in_directory(
            &options,
            &connector,
            &mut reporter,
            command.snapshots_dir,
        )
        .await;

        if !reporter.1.failures.is_empty() {
            println!();
            println!("{}", reporter.1.report());

            exit(1)
        }

        Ok(())
    }

    pub(super) async fn bench<Setup: ConnectorSetup>(
        setup: Setup,
        command: BenchCommand,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let configuration = ndc_test::ReportConfiguration {
            samples: command.samples,
            tolerance: command.tolerance,
        };

        let connector = make_connector_adapter(setup, command.configuration).await?;
        let mut reporter = (ConsoleReporter::new(), TestResults::default());

        let reports = ndc_test::bench_snapshots_in_directory(
            &configuration,
            &connector,
            &mut reporter,
            command.snapshots_dir,
        )
        .await
        .map_err(|e| e.to_string())?;

        println!();
        println!("{}", ndc_test::benchmark_report(&configuration, reports));

        if !reporter.1.failures.is_empty() {
            exit(1);
        }

        Ok(())
    }

    async fn make_connector_adapter<Setup: ConnectorSetup>(
        setup: Setup,
        configuration_path: PathBuf,
    ) -> Result<ConnectorAdapter<Setup::Connector>, Box<dyn Error + Send + Sync>> {
        let mut metrics = Registry::new();
        let configuration = setup.parse_configuration(&configuration_path).await?;
        let state = setup.try_init_state(&configuration, &mut metrics).await?;
        Ok(ConnectorAdapter {
            configuration,
            state,
        })
    }
}

async fn check_health(CheckHealthCommand { host, port }: CheckHealthCommand) -> Result<()> {
    match check_health::check_health(host, port).await {
        Ok(()) => {
            println!("Health check succeeded.");
            Ok(())
        }
        Err(err) => {
            println!("Health check failed.");
            Err(err.into())
        }
    }
}
