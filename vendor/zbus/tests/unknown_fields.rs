//! TaskMan fork: RUSTSEC-2026-0724 over a real socket.
#![cfg(all(unix, feature = "p2p", feature = "async-io"))]

use std::{io::Write, os::unix::net::UnixStream};

use async_io::Async;
use futures_util::StreamExt;
use ntest::timeout;
use zbus::{Guid, MessageStream, block_on, connection::Builder};

/// A signal named `member`, with `extra` as its last header field.
fn signal(member: &[u8; 4], flags: u8, extra: &[u8]) -> Vec<u8> {
    let mut fields = vec![1, 1, b'o', 0, 2, 0, 0, 0, b'/', b'a', 0, 0, 0, 0, 0, 0];
    fields.extend([2, 1, b's', 0, 3, 0, 0, 0, b'a', b'.', b'b', 0, 0, 0, 0, 0]);
    fields.extend([3, 1, b's', 0, 4, 0, 0, 0]);
    fields.extend(member);
    fields.push(0);
    if !extra.is_empty() {
        fields.resize(fields.len().next_multiple_of(8), 0);
        fields.extend(extra);
    }
    let mut bytes = vec![b'l', 4, flags, 1, 0, 0, 0, 0, 1, 0, 0, 0];
    bytes.extend((fields.len() as u32).to_le_bytes());
    bytes.extend(fields);
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    bytes
}

#[test]
#[timeout(15000)]
fn a_message_from_the_future_does_not_end_the_connection() {
    block_on(async {
        let (mut peer, socket) = UnixStream::pair().unwrap();
        let connection =
            Builder::authenticated_socket(Async::new(socket).unwrap(), Guid::generate())
                .unwrap()
                .p2p()
                .build()
                .await
                .unwrap();
        let mut messages = MessageStream::from(&connection);

        peer.write_all(&signal(b"Fild", 0, &[10, 1, b's', 0, 1, 0, 0, 0, b'x', 0]))
            .unwrap();
        peer.write_all(&signal(b"Flag", 0x80, &[])).unwrap();
        peer.write_all(&signal(b"Last", 0, &[])).unwrap();
        for member in ["Fild", "Flag", "Last"] {
            let message = messages.next().await.unwrap().unwrap();
            assert_eq!(message.header().member().unwrap(), member);
        }
        assert!(!connection.is_closed());
    });
}
