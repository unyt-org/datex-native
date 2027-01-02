use core::time::Duration;
use std::ops::Deref;

use bytes::Bytes;
use datex_core::{
    macros::Datex,
    network::{
        com_hub::{
            errors::ComInterfaceCreateError,
            managers::com_interface_manager::ComInterfaceAsyncFactoryResult,
        },
        com_interfaces::{
            com_interface::{
                factory::{
                    ComInterfaceAsyncFactory, ComInterfaceConfiguration,
                    SendCallback, SendFailure, SendSuccess,
                    SocketConfiguration, SocketProperties,
                },
                properties::{
                    ComInterfaceProperties, InterfaceDirection,
                    ReconnectionConfig,
                },
            },
            default_setup_data::{
                http::http_client::HTTPClientInterfaceSetupData,
                http_common::parse_http_url,
            },
        },
    },
};
use log::warn;
use reqwest::header::CONTENT_TYPE;

/// Header that marks a request as a receive request
const DATEX_RECEIVE_HEADER: &str = "x-datex-receive";

const DATEX_SESSION_HEADER: &str = "x-datex-session";

#[derive(Datex, Clone)]
#[datex(structural)]
pub struct HTTPClientInterfaceSetupDataNative(pub HTTPClientInterfaceSetupData);
impl Deref for HTTPClientInterfaceSetupDataNative {
    type Target = HTTPClientInterfaceSetupData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl HTTPClientInterfaceSetupDataNative {
    const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

    async fn create_interface(
        self,
    ) -> Result<ComInterfaceConfiguration, ComInterfaceCreateError> {
        let address = parse_http_url(&self.url).map_err(|_| {
            ComInterfaceCreateError::InvalidSetupData(
                "Invalid HTTP URL".to_string(),
            )
        })?;
        if address.scheme() != "http" && address.scheme() != "https" {
            return Err(ComInterfaceCreateError::InvalidSetupData(
                "Invalid HTTP URL scheme".to_string(),
            ));
        }
        let url = address.to_string();

        let client = reqwest::Client::new();

        let socket_properties = SocketProperties::new(InterfaceDirection::InOut, 1);
        let session = socket_properties.uuid().to_string();

        let mut receive_response =
            Self::open_receive_stream(&client, &url, &session).await?;

        Ok(ComInterfaceConfiguration::new_single_socket(
            ComInterfaceProperties {
                name: Some(self.url.clone()),
                ..Self::get_default_properties()
            },
            SocketConfiguration::new_in_out(
                socket_properties,
                async gen move {
                    loop {
                        match receive_response.chunk().await {
                            Ok(Some(chunk)) if chunk.is_empty() => continue,
                            Ok(Some(chunk)) => yield Ok(chunk.to_vec()),
                            // server ended the response
                            Ok(None) => break,
                            Err(e) => {
                                warn!("HTTP receive stream error: {e:#?}");
                                break;
                            }
                        }
                    }
                },
                SendCallback::new_async(move |block: Vec<u8>| {
                    let client = client.clone();
                    let url = url.clone();
                    let session = session.clone();
                    async move { Self::post_block(&client, &url, &session, block).await }
                }),
            ),
        ))
    }

    async fn open_receive_stream(
        client: &reqwest::Client,
        url: &str,
        session: &str,
    ) -> Result<reqwest::Response, ComInterfaceCreateError> {
        let response = tokio::time::timeout(
            Self::OPEN_TIMEOUT,
            client
                .post(url)
                .header(CONTENT_TYPE, "application/octet-stream")
                .header(DATEX_RECEIVE_HEADER, "true")
                .header(DATEX_SESSION_HEADER, session)
                .send(),
        )
            .await
            .map_err(|_| {
                ComInterfaceCreateError::connection_error_with_details(
                    "Connection timed out",
                )
            })?
            .map_err(ComInterfaceCreateError::connection_error_with_details)?;

        let status = response.status();
        if !status.is_success() {
            return Err(ComInterfaceCreateError::connection_error_with_details(
                format!("HTTP {status}"),
            ));
        }

        Ok(response)
    }

    /// Sends one block as POST request
    async fn post_block(
        client: &reqwest::Client,
        url: &str,
        session: &str,
        block: Vec<u8>,
    ) -> Result<SendSuccess, SendFailure> {
        let body = Bytes::from(block);

        let response = client
            .post(url)
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(DATEX_SESSION_HEADER, session)
            .body(body.clone())
            .send()
            .await
            .map_err(|e| {
                warn!("HTTP request error: {e:#?}");
                SendFailure::new(body.to_vec())
            })?;

        let status = response.status();
        if status.is_success() {
            Ok(SendSuccess::Sent)
        } else {
            warn!("HTTP request failed with status: {status}");
            Err(SendFailure::new(body.to_vec()))
        }
    }
}

impl ComInterfaceAsyncFactory for HTTPClientInterfaceSetupDataNative {
    fn create_interface(self) -> ComInterfaceAsyncFactoryResult {
        Box::pin(self.create_interface())
    }

    fn get_default_properties() -> ComInterfaceProperties {
        HTTPClientInterfaceSetupData::get_default_properties()
    }

    fn get_reconnection_config() -> ReconnectionConfig {
        ReconnectionConfig::reconnect()
    }
}