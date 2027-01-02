use log::{info, warn};
use bytes::Bytes;
use core::{convert::Infallible, str::FromStr};
use http_body_util::{BodyExt, StreamBody};
use hyper::{
    HeaderMap, Method,
    body::{Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::{
    collections::HashMap,
    net::SocketAddr,
    ops::Deref,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::wrappers::UnboundedReceiverStream;

use datex_core::{
    macros::Datex,
    network::{
        com_hub::errors::ComInterfaceCreateError,
        com_interfaces::{
            com_interface::{
                factory::{
                    ComInterfaceAsyncFactory, ComInterfaceAsyncFactoryResult,
                    ComInterfaceConfiguration, SendCallback, SendFailure,
                    SendSuccess, SocketConfiguration, SocketProperties,
                },
                properties::{ComInterfaceProperties, InterfaceDirection},
            },
            default_setup_data::http::http_server::HTTPServerInterfaceSetupData,
        },
    },
};

/// Header that marks a request as a receive request
const DATEX_RECEIVE_HEADER: &str = "x-datex-receive";
/// Header to link send requests to the receive stream of the same client
const DATEX_SESSION_HEADER: &str = "x-datex-session";

type Chunk = Result<Frame<Bytes>, Infallible>;
type ResponseBody = StreamBody<UnboundedReceiverStream<Chunk>>;
type Sessions = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Vec<u8>>>>>;

pub struct HttpRequest {
    body: Bytes,
    response_tx: mpsc::UnboundedSender<Chunk>,
    /// only set for receive requests
    session_rx: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
}

fn get_session(headers: &HeaderMap) -> Option<String> {
    headers
        .get(DATEX_SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// Opens a new session for a receive request
fn open_session(
    sessions: &Sessions,
    session: Option<String>,
    body: &Bytes,
) -> mpsc::UnboundedReceiver<Vec<u8>> {
    let (tx, rx) = mpsc::unbounded_channel();
    if !body.is_empty() {
        let _ = tx.send(body.to_vec());
    }
    let mut sessions = sessions.lock().unwrap();
    sessions.retain(|_, tx| !tx.is_closed());
    if let Some(session) = session {
        sessions.insert(session, tx);
    }
    rx
}

/// Send a block to the receive stream of the session
fn send_to_session(sessions: &Sessions, session: &str, body: &Bytes) -> bool {
    sessions
        .lock()
        .unwrap()
        .get(session)
        .is_some_and(|tx| tx.send(body.to_vec()).is_ok())
}

fn with_cors(builder: hyper::http::response::Builder) -> hyper::http::response::Builder {
    builder
        .header("access-control-allow-origin", "*")
        .header("access-control-allow-methods", "POST, OPTIONS")
        .header(
            "access-control-allow-headers",
            "content-type, x-datex-receive, x-datex-session",
        )
}

fn empty_body() -> ResponseBody {
    let (_tx, rx) = mpsc::unbounded_channel::<Chunk>();
    StreamBody::new(UnboundedReceiverStream::new(rx))
}

async fn run_http_server(
    listener: TcpListener,
    incoming: mpsc::UnboundedSender<HttpRequest>,
) {
    let sessions = Sessions::default();
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                warn!("HTTP accept error: {e:?}");
                continue;
            }
        };
        let incoming = incoming.clone();
        let sessions = sessions.clone();

        tokio::spawn(async move {
            let service = service_fn(move |req: hyper::Request<Incoming>| {
                let incoming = incoming.clone();
                let sessions = sessions.clone();
                async move {
                    let (parts, body) = req.into_parts();

                    // Handle CORS preflight request
                    if parts.method == Method::OPTIONS {
                        return Ok::<_, hyper::Error>(
                            with_cors(hyper::Response::builder())
                                .status(204)
                                .body(empty_body())
                                .unwrap(),
                        );
                    }

                    let body = body.collect().await?.to_bytes();
                    let session = get_session(&parts.headers);
                    let is_receive =
                        parts.headers.contains_key(DATEX_RECEIVE_HEADER);

                    // send request with session
                    if !is_receive && let Some(session) = &session {
                        let status = if send_to_session(&sessions, session, &body) {
                            200
                        } else {
                            warn!("Rejected HTTP request for closed session {session}");
                            410
                        };
                        return Ok(with_cors(hyper::Response::builder())
                            .status(status)
                            .body(empty_body())
                            .unwrap());
                    }

                    let session_rx = is_receive
                        .then(|| open_session(&sessions, session, &body));
                    let (response_tx, response_rx) =
                        mpsc::unbounded_channel::<Chunk>();

                    let _ = incoming.send(HttpRequest {
                        body,
                        response_tx,
                        session_rx,
                    });

                    Ok(with_cors(hyper::Response::builder())
                        .header("content-type", "application/datex")
                        .header("x-content-type-options", "nosniff")
                        .header("cache-control", "no-cache")
                        .header("x-accel-buffering", "no")
                        .body(StreamBody::new(UnboundedReceiverStream::new(
                            response_rx,
                        )))
                        .unwrap())
                }
            });

            if let Err(e) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                warn!("HTTP connection error: {e:?}");
            }
        });
    }
}

#[derive(Datex, Clone)]
#[datex(structural)]
pub struct HTTPServerInterfaceSetupDataNative(pub HTTPServerInterfaceSetupData);
impl Deref for HTTPServerInterfaceSetupDataNative {
    type Target = HTTPServerInterfaceSetupData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl HTTPServerInterfaceSetupDataNative {
    async fn create_interface(
        self,
    ) -> Result<ComInterfaceConfiguration, ComInterfaceCreateError> {
        let addr = SocketAddr::from_str(&self.bind_address)
            .map_err(ComInterfaceCreateError::invalid_setup_data)?;

        let listener = TcpListener::bind(addr).await.map_err(|e| {
            ComInterfaceCreateError::connection_error_with_details(e)
        })?;

        let (incoming_tx, mut incoming_rx) =
            mpsc::unbounded_channel::<HttpRequest>();
        tokio::spawn(run_http_server(listener, incoming_tx));

        Ok(ComInterfaceConfiguration::new_multi_socket(
            ComInterfaceProperties {
                name: Some(addr.to_string()),
                connectable_interfaces:
                HTTPServerInterfaceSetupData::get_clients_setup_data(
                    self.0.accept_addresses,
                )?,
                ..Self::get_default_properties()
            },
            async gen move {
                while let Some(mut request) = incoming_rx.recv().await {
                    yield Ok(match request.session_rx.take() {
                        Some(rx) => handle_receive_request(request, rx),
                        None => handle_send_request(request),
                    });
                }
            },
        ))
    }
}

fn handle_send_request(request: HttpRequest) -> SocketConfiguration {
    let request_body = request.body.to_vec();
    SocketConfiguration::new_in(
        SocketProperties::new(InterfaceDirection::In, 1),
        async gen move {
            yield Ok(request_body);
        },
    )
}

fn handle_receive_request(
    request: HttpRequest,
    mut in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
) -> SocketConfiguration {
    let response_tx = request.response_tx;
    let closed_tx = response_tx.clone();

    SocketConfiguration::new_in_out(
        SocketProperties::new(InterfaceDirection::InOut, 1),
        async gen move {
            loop {
                let next = tokio::select! {
                    data = in_rx.recv() => data,
                    _ = closed_tx.closed() => break,
                };
                match next {
                    Some(data) => yield Ok(data),
                    None => {
                        closed_tx.closed().await;
                        break;
                    }
                }
            }
        },
        SendCallback::new_sync(move |block: Vec<u8>| {
            response_tx
                .send(Ok(Frame::data(Bytes::from(block))))
                .map(|_| SendSuccess::Sent)
                .map_err(|e| {
                    warn!("HTTP response send error: client disconnected");
                    let block = e
                        .0
                        .ok()
                        .and_then(|frame| frame.into_data().ok())
                        .map(Vec::from)
                        .unwrap_or_default();
                    SendFailure::new(block)
                })
        }),
    )
}

impl ComInterfaceAsyncFactory for HTTPServerInterfaceSetupDataNative {
    fn create_interface(self) -> ComInterfaceAsyncFactoryResult {
        Box::pin(self.create_interface())
    }

    fn get_default_properties() -> ComInterfaceProperties {
        HTTPServerInterfaceSetupData::get_default_properties()
    }
}