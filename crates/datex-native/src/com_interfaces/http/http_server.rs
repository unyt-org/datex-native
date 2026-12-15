use bytes::Bytes;
use core::{convert::Infallible, str::FromStr};
use http_body_util::{BodyExt, StreamBody};
use hyper::{
    HeaderMap, Method, Uri,
    body::{Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::{net::SocketAddr, ops::Deref};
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
use log::{info, warn};

/// Header that marks a request as a receive request
const DATEX_RECEIVE_HEADER: &str = "x-datex-receive";

type Chunk = Result<Frame<Bytes>, Infallible>;

pub struct HttpRequest {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    response_tx: mpsc::UnboundedSender<Chunk>,
}

impl HttpRequest {
    fn is_receive(&self) -> bool {
        self.headers.contains_key(DATEX_RECEIVE_HEADER)
    }
}

async fn run_http_server(
    listener: TcpListener,
    incoming: mpsc::UnboundedSender<HttpRequest>,
) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                warn!("HTTP accept error: {e:?}");
                continue;
            }
        };
        let incoming = incoming.clone();

        tokio::spawn(async move {
            let service = service_fn(move |req: hyper::Request<Incoming>| {
                let incoming = incoming.clone();
                async move {
                    let (parts, body) = req.into_parts();

                    // Handle CORS preflight request
                    if parts.method == Method::OPTIONS {
                        let (_tx, rx) = mpsc::unbounded_channel::<Chunk>();
                        return Ok(hyper::Response::builder()
                            .status(204)
                            .header("access-control-allow-origin", "*")
                            .header("access-control-allow-methods", "POST, OPTIONS")
                            .header("access-control-allow-headers", "content-type, x-datex-receive")
                            .body(StreamBody::new(UnboundedReceiverStream::new(rx)))
                            .unwrap());
                    }

                    let body = body.collect().await?.to_bytes();

                    let (response_tx, response_rx) =
                        mpsc::unbounded_channel::<Chunk>();

                    let _ = incoming.send(HttpRequest {
                        method: parts.method,
                        uri: parts.uri,
                        headers: parts.headers,
                        body,
                        response_tx,
                    });

                    Ok::<_, hyper::Error>(
                        hyper::Response::builder()
                            .header("content-type", "application/datex")
                            .header("cache-control", "no-cache")
                            .header("x-accel-buffering", "no")
                            .body(StreamBody::new(
                                UnboundedReceiverStream::new(response_rx),
                            ))
                            .unwrap(),
                    )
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
                // create new tmp socket for each new incoming request
                while let Some(request) = incoming_rx.recv().await {
                    let is_receive = request.is_receive();
                    info!(
                        "Accepted new HTTP request: {} {} ({})",
                        request.method,
                        request.uri,
                        if is_receive { "receive" } else { "send" }
                    );
                    // yield new socket data
                    if is_receive {
                        yield Ok(handle_receive_request(request));
                    } else {
                        yield Ok(handle_send_request(request));
                    }
                }
            },
        ))
    }
}

fn handle_send_request(request: HttpRequest) -> SocketConfiguration {
    let request_body = request.body.to_vec();
    SocketConfiguration::new_in(
        SocketProperties::new(InterfaceDirection::In, 1),
        // handle request data
        async gen move {
            yield Ok(request_body);
        },
    )
}

fn handle_receive_request(request: HttpRequest) -> SocketConfiguration {
    let response_tx = request.response_tx;
    SocketConfiguration::new_out(
        SocketProperties::new(InterfaceDirection::Out, 1),
        // each socket send callback call is streamed to the client as one chunk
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