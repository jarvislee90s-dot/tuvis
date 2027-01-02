//! Windows 连接归属测试：选择逻辑用合成表，Win32 解码用本测试创建的回环连接。

#![cfg(all(test, windows))]

use std::net::SocketAddr;

use super::{credential_source, select_established_peer, tcp_table, Connection, CredentialSource};

#[test]
fn explicit_service_does_not_inherit_default_credentials() {
    let a = (loopback(A_SERVICE_PORT), A_SERVICE_PID);
    let b = (loopback(B_SERVICE_PORT), B_SERVICE_PID);
    assert_eq!(
        credential_source(a, Some(a), None),
        Some(CredentialSource::Registered)
    );
    assert_eq!(
        credential_source(a, Some(a), Some(a.0)),
        Some(CredentialSource::Registered)
    );
    assert_eq!(
        credential_source(b, Some(a), Some(b.0)),
        Some(CredentialSource::Explicit)
    );
    assert_eq!(
        credential_source(b, None, Some(b.0)),
        Some(CredentialSource::Explicit)
    );
    assert_eq!(credential_source(a, Some(a), Some(b.0)), None);
    assert_eq!(credential_source(b, Some(a), None), None);
    assert_eq!(
        credential_source((a.0, B_SERVICE_PID), Some(a), Some(a.0)),
        None
    );
}

// 启动形态只取决于实际端点和显式端点，不取决于凭据来源。
#[test]
fn registered_service_with_explicit_matching_endpoint_has_explicit_launch_form() {
    let actual = (loopback(A_SERVICE_PORT), A_SERVICE_PID);
    assert_eq!(
        credential_source(actual, Some(actual), Some(actual.0)),
        Some(CredentialSource::Registered)
    );
    assert_eq!(
        super::windows_launch_form(actual.0, Some(actual.0)),
        Some("explicit")
    );
}

#[test]
fn endpoint_without_explicit_argument_has_managed_launch_form() {
    assert_eq!(
        super::windows_launch_form(loopback(A_SERVICE_PORT), None),
        Some("managed")
    );
}

#[test]
fn mismatched_explicit_endpoint_is_rejected() {
    assert_eq!(
        super::windows_launch_form(loopback(A_SERVICE_PORT), Some(loopback(B_SERVICE_PORT))),
        None
    );
}

#[test]
fn windows_tcp_table_reports_both_ends_of_real_loopback() {
    use std::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let server_addr = listener.local_addr().unwrap();
    let client = TcpStream::connect(server_addr).unwrap();
    let (_server, client_addr) = listener.accept().unwrap();
    assert_eq!(client.local_addr().unwrap(), client_addr);
    let pid = std::process::id();
    let rows = tcp_table::established_connections().expect("Win32 OWNER_PID TCP table");
    for (local, remote) in [(client_addr, server_addr), (server_addr, client_addr)] {
        assert!(rows
            .iter()
            .any(|row| row.local == local && row.remote == remote && row.pid == pid));
    }
    assert_eq!(
        super::established_service_peer(pid),
        None,
        "one process is not a distinct service peer"
    );
}

// A = default registered service, B = independent explicit service.
const A_TUI_PID: u32 = 43_408;
const A_SERVICE_PID: u32 = 18_544;
const A_TUI_PORT: u16 = 21_491;
const A_SERVICE_PORT: u16 = 3_399;

const B_TUI_PID: u32 = 27_000;
const B_SERVICE_PID: u32 = 35_660;
const B_TUI_PORT: u16 = 35_042;
const B_SERVICE_PORT: u16 = 3_391;

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn wildcard(port: u16) -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], port))
}

fn external(port: u16) -> SocketAddr {
    SocketAddr::from(([192, 0, 2, 10], port))
}

/// TUI-side ESTABLISHED row: local ephemeral port -> remote service port.
fn tui_row(tui_pid: u32, tui_port: u16, service_port: u16) -> Connection {
    Connection {
        pid: tui_pid,
        local: loopback(tui_port),
        remote: loopback(service_port),
    }
}

/// Service-side ESTABLISHED row: local service port -> remote TUI port.
fn service_row(service_pid: u32, service_port: u16, tui_port: u16) -> Connection {
    Connection {
        pid: service_pid,
        local: loopback(service_port),
        remote: loopback(tui_port),
    }
}

/// LISTEN row shape from the TCP table: unspecified remote, remote port 0.
fn listener_row(pid: u32, port: u16) -> Connection {
    Connection {
        pid,
        local: wildcard(port),
        remote: wildcard(0),
    }
}

#[test]
fn selects_service_peer_using_the_reverse_four_tuple() {
    let rows = [
        tui_row(A_TUI_PID, A_TUI_PORT, A_SERVICE_PORT),
        service_row(A_SERVICE_PID, A_SERVICE_PORT, A_TUI_PORT),
        listener_row(A_SERVICE_PID, A_SERVICE_PORT),
    ];

    let peer = select_established_peer(A_TUI_PID, &rows)
        .expect("the reverse four-tuple must identify the owning service");

    assert_eq!(
        peer.endpoint,
        loopback(A_SERVICE_PORT),
        "the peer endpoint must be the TUI's remote service endpoint"
    );
    assert_eq!(
        peer.pid, A_SERVICE_PID,
        "the peer pid must come from the reverse row owner, not the TUI pid"
    );
}

#[test]
fn each_tui_selects_its_own_peer_when_default_a_and_independent_b_are_both_live() {
    let rows = [
        tui_row(A_TUI_PID, A_TUI_PORT, A_SERVICE_PORT),
        service_row(A_SERVICE_PID, A_SERVICE_PORT, A_TUI_PORT),
        listener_row(A_SERVICE_PID, A_SERVICE_PORT),
        tui_row(B_TUI_PID, B_TUI_PORT, B_SERVICE_PORT),
        service_row(B_SERVICE_PID, B_SERVICE_PORT, B_TUI_PORT),
        listener_row(B_SERVICE_PID, B_SERVICE_PORT),
    ];

    let default_peer = select_established_peer(A_TUI_PID, &rows)
        .expect("the default A window must keep its own service");
    assert_eq!(default_peer.endpoint, loopback(A_SERVICE_PORT));
    assert_eq!(default_peer.pid, A_SERVICE_PID);

    let explicit_peer = select_established_peer(B_TUI_PID, &rows)
        .expect("the B1 window must select B, not the registered default A");
    assert_eq!(
        explicit_peer.endpoint,
        loopback(B_SERVICE_PORT),
        "the B1 window must not be redirected to default A"
    );
    assert_eq!(explicit_peer.pid, B_SERVICE_PID);
}

#[test]
fn observer_polling_is_not_an_outgoing_service_connection() {
    let observer_port = A_SERVICE_PORT + 100;
    let tuvis_pid = A_SERVICE_PID + 1;
    let rows = [
        tui_row(A_TUI_PID, A_TUI_PORT, A_SERVICE_PORT),
        service_row(A_SERVICE_PID, A_SERVICE_PORT, A_TUI_PORT),
        listener_row(A_SERVICE_PID, A_SERVICE_PORT),
        listener_row(A_TUI_PID, observer_port),
        service_row(A_TUI_PID, observer_port, A_TUI_PORT + 10),
        tui_row(tuvis_pid, A_TUI_PORT + 10, observer_port),
    ];
    let peer = select_established_peer(A_TUI_PID, &rows).expect("observer traffic must not hide A");
    assert_eq!(peer.pid, A_SERVICE_PID);
}

#[test]
fn rejects_ambiguous_peer_when_one_tui_connects_to_two_services() {
    let rows = [
        tui_row(A_TUI_PID, A_TUI_PORT, A_SERVICE_PORT),
        service_row(A_SERVICE_PID, A_SERVICE_PORT, A_TUI_PORT),
        listener_row(A_SERVICE_PID, A_SERVICE_PORT),
        tui_row(A_TUI_PID, A_TUI_PORT + 1, B_SERVICE_PORT),
        service_row(B_SERVICE_PID, B_SERVICE_PORT, A_TUI_PORT + 1),
        listener_row(B_SERVICE_PID, B_SERVICE_PORT),
    ];

    assert!(
        select_established_peer(A_TUI_PID, &rows).is_none(),
        "two distinct service peers must be rejected instead of first-wins"
    );
}

#[test]
fn rejects_when_second_service_reverse_row_is_missing_b2() {
    // B2 核心回归：W 同时连 A 与 B，但 B 反向入向记录缺失时绝不误放行 A。
    let rows = [
        tui_row(A_TUI_PID, A_TUI_PORT, A_SERVICE_PORT),
        service_row(A_SERVICE_PID, A_SERVICE_PORT, A_TUI_PORT),
        listener_row(A_SERVICE_PID, A_SERVICE_PORT),
        tui_row(A_TUI_PID, A_TUI_PORT + 1, B_SERVICE_PORT),
    ];

    assert!(
        select_established_peer(A_TUI_PID, &rows).is_none(),
        "missing reverse row for service B must fail closed instead of returning A"
    );
}

#[test]
fn rejects_listening_only_tui_socket() {
    let rows = [
        listener_row(A_TUI_PID, A_TUI_PORT),
        listener_row(A_SERVICE_PID, A_SERVICE_PORT),
    ];

    assert!(
        select_established_peer(A_TUI_PID, &rows).is_none(),
        "a listening socket is not an established peer"
    );
}

#[test]
fn rejects_reverse_rows_that_do_not_mirror_the_tui_tuple() {
    let cases = [
        (
            "wrong client port",
            service_row(A_SERVICE_PID, A_SERVICE_PORT, A_TUI_PORT + 1),
        ),
        (
            "wrong client address",
            Connection {
                pid: A_SERVICE_PID,
                local: loopback(A_SERVICE_PORT),
                remote: external(A_TUI_PORT),
            },
        ),
        (
            "wrong service port",
            Connection {
                pid: A_SERVICE_PID,
                local: loopback(A_SERVICE_PORT + 1),
                remote: loopback(A_TUI_PORT),
            },
        ),
    ];

    for (label, reverse) in cases {
        let rows = [
            tui_row(A_TUI_PID, A_TUI_PORT, A_SERVICE_PORT),
            reverse,
            listener_row(A_SERVICE_PID, A_SERVICE_PORT),
        ];
        assert!(
            select_established_peer(A_TUI_PID, &rows).is_none(),
            "{label}: a reverse row must mirror both addresses and both ports"
        );
    }
}

#[test]
fn allows_multiple_connections_to_the_same_service_peer() {
    let second_tui_port = A_TUI_PORT + 1;
    let rows = [
        tui_row(A_TUI_PID, A_TUI_PORT, A_SERVICE_PORT),
        service_row(A_SERVICE_PID, A_SERVICE_PORT, A_TUI_PORT),
        tui_row(A_TUI_PID, second_tui_port, A_SERVICE_PORT),
        service_row(A_SERVICE_PID, A_SERVICE_PORT, second_tui_port),
        listener_row(A_SERVICE_PID, A_SERVICE_PORT),
    ];

    let peer = select_established_peer(A_TUI_PID, &rows)
        .expect("multiple connections to one service are one peer, not ambiguity");
    assert_eq!(peer.endpoint, loopback(A_SERVICE_PORT));
    assert_eq!(peer.pid, A_SERVICE_PID);
}

#[test]
fn ignores_non_loopback_connections_when_a_loopback_peer_exists() {
    let remote_service_pid = 9_999;
    let remote_service_port = 4_443;
    let rows = [
        Connection {
            pid: A_TUI_PID,
            local: loopback(A_TUI_PORT + 1),
            remote: external(remote_service_port),
        },
        Connection {
            pid: remote_service_pid,
            local: external(remote_service_port),
            remote: loopback(A_TUI_PORT + 1),
        },
        tui_row(A_TUI_PID, A_TUI_PORT, A_SERVICE_PORT),
        service_row(A_SERVICE_PID, A_SERVICE_PORT, A_TUI_PORT),
        listener_row(A_SERVICE_PID, A_SERVICE_PORT),
    ];

    let peer = select_established_peer(A_TUI_PID, &rows)
        .expect("the loopback service peer must remain selectable");
    assert_eq!(
        peer.endpoint,
        loopback(A_SERVICE_PORT),
        "non-loopback connections must not become candidate peers"
    );
    assert_eq!(peer.pid, A_SERVICE_PID);
}

#[test]
fn rejects_when_only_non_loopback_connections_exist() {
    let remote_service_pid = 9_999;
    let remote_service_port = 4_443;
    let rows = [
        Connection {
            pid: A_TUI_PID,
            local: loopback(A_TUI_PORT),
            remote: external(remote_service_port),
        },
        Connection {
            pid: remote_service_pid,
            local: external(remote_service_port),
            remote: loopback(A_TUI_PORT),
        },
        Connection {
            pid: A_TUI_PID,
            local: external(A_TUI_PORT + 1),
            remote: loopback(A_SERVICE_PORT),
        },
        Connection {
            pid: A_SERVICE_PID,
            local: loopback(A_SERVICE_PORT),
            remote: external(A_TUI_PORT + 1),
        },
    ];

    assert!(
        select_established_peer(A_TUI_PID, &rows).is_none(),
        "non-loopback local or remote endpoints must not produce a peer"
    );
}
