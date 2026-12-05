pub mod http_client;
pub mod http_server;

#[cfg(test)]
mod tests {
    use crate::com_interfaces::{
        http::{
            http_client::HTTPClientInterfaceSetupDataNative,
            http_server::HTTPServerInterfaceSetupDataNative,
        },
        tests::{
            test_receive_block, test_send_block_async_callback,
            test_send_block_sync_once_callback,
        },
    };
    use datex_core::network::com_interfaces::com_interface::factory::ComInterfaceAsyncFactory;
    use ntest_timeout::timeout;
    use tokio::join;

    use datex_core::{
        global::{
            dxb_block::dxb_builder::DXBBlockBuilder,
            protocol_structures::{
                block_header::BlockId, routing_header::EndpointReceivers,
            },
        },
        network::com_interfaces::default_setup_data::http::{
            http_client::HTTPClientInterfaceSetupData,
            http_server::HTTPServerInterfaceSetupData,
        },
        utils::async_iterators::async_next_pin_box,
        values::core_values::endpoint::Endpoint,
    };

    fn build_example_block(body: &[u8]) -> Vec<u8> {
        DXBBlockBuilder::new(Endpoint::LOCAL, BlockId::default())
            .with_body(body)
            .with_is_end_of_context(true)
            .with_is_end_of_section(true)
            .build_unencrypted()
            .build_addressed_block(
                EndpointReceivers::new_single(Endpoint::LOCAL),
                0,
                false,
            )
    }

    #[tokio::test]
    #[timeout(100000)]
    async fn test_connect_and_communicate() {
        let address = "0.0.0.0:45679".to_string();

        let mut server_interface_configuration =
            HTTPServerInterfaceSetupDataNative(HTTPServerInterfaceSetupData {
                bind_address: address.clone(),
                accept_addresses: None,
            })
            .create_interface()
            .await
            .unwrap();

        let mut client_interface_configuration =
            HTTPClientInterfaceSetupDataNative(HTTPClientInterfaceSetupData {
                url: format!("http://{}", address),
            })
            .create_interface()
            .await
            .unwrap();

        // get client socket
        let client_socket = async_next_pin_box(
            &mut client_interface_configuration.new_sockets_iterator,
        )
        .await
        .unwrap()
        .unwrap();

        // check client properties
        assert_eq!(
            client_interface_configuration.properties.name,
            Some(format!("http://{}", address)),
        );
        assert_eq!(client_interface_configuration.properties.channel, "http");
        assert_eq!(
            client_interface_configuration.properties.interface_type,
            "http-client"
        );

        // check server properties
        assert_eq!(
            server_interface_configuration.properties.name,
            Some(address)
        );
        assert_eq!(server_interface_configuration.properties.channel, "http");
        assert_eq!(
            server_interface_configuration.properties.interface_type,
            "http-server"
        );

        // send data from client to server and back
        let message = build_example_block(b"request");
        let message_clone = message.clone();

        let response_message = build_example_block(b"response");
        let response_message_clone = response_message.clone();

        join!(
            async move {
                // get tmp socket on server side
                let server_socket = async_next_pin_box(
                    &mut server_interface_configuration.new_sockets_iterator,
                )
                .await
                .unwrap()
                .unwrap();
                // receive data on server
                test_receive_block(
                    &mut server_socket.iterator.unwrap(),
                    message_clone,
                )
                .await;

                // send data from server to client (sent via HTTP response)
                test_send_block_sync_once_callback(
                    &server_socket.send_callback,
                    response_message_clone.clone(),
                );
            },
            async move {
                // sleep 100ms to wait for server to accept connections
                tokio::time::sleep(core::time::Duration::from_millis(100))
                    .await;
                // send data from client to server
                test_send_block_async_callback(
                    &client_socket.send_callback,
                    message,
                )
                .await;

                // receive response data on client
                test_receive_block(
                    &mut client_socket.iterator.unwrap(),
                    response_message,
                )
                .await;
            }
        );
    }
}
