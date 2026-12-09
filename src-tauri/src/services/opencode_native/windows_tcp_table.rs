//! 只读取 Win32 本机已建立 TCP 连接及归属 PID。

use super::Connection;
use std::mem::size_of;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_TCP_STATE_ESTAB,
    MIB_TCP_STATE_LISTEN, TCP_TABLE_OWNER_PID_ALL,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

const MAX_TABLE_BYTES: u32 = 16 * 1024 * 1024;

pub(super) fn established_connections() -> Option<Vec<Connection>> {
    let mut rows = Vec::new();
    for row in tcp_rows::<MIB_TCPROW_OWNER_PID>(u32::from(AF_INET.0))? {
        if row.dwState == MIB_TCP_STATE_ESTAB.0 as u32
            || row.dwState == MIB_TCP_STATE_LISTEN.0 as u32
        {
            let address = |ip: u32, port| {
                SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::from(ip.to_ne_bytes()),
                    decode_port(port),
                ))
            };
            rows.push(Connection {
                local: address(row.dwLocalAddr, row.dwLocalPort),
                remote: address(row.dwRemoteAddr, row.dwRemotePort),
                pid: row.dwOwningPid,
            });
        }
    }
    for row in tcp_rows::<MIB_TCP6ROW_OWNER_PID>(u32::from(AF_INET6.0))? {
        if row.dwState == MIB_TCP_STATE_ESTAB.0 as u32
            || row.dwState == MIB_TCP_STATE_LISTEN.0 as u32
        {
            let address = |ip, port, scope| {
                SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(ip),
                    decode_port(port),
                    0,
                    scope,
                ))
            };
            rows.push(Connection {
                local: address(row.ucLocalAddr, row.dwLocalPort, row.dwLocalScopeId),
                remote: address(row.ucRemoteAddr, row.dwRemotePort, row.dwRemoteScopeId),
                pid: row.dwOwningPid,
            });
        }
    }
    Some(rows)
}

fn decode_port(port: u32) -> u16 {
    u16::from_be_bytes(port.to_ne_bytes()[..2].try_into().expect("TCP port width"))
}

fn tcp_rows<Row: Copy>(family: u32) -> Option<Vec<Row>> {
    // Win32 OWNER_PID 表以 DWORD 计数开头，两种行均由整数及字节数组组成。
    const HEADER: usize = size_of::<u32>();
    let mut bytes = 0;
    for _ in 0..4 {
        if bytes > MAX_TABLE_BYTES {
            return None;
        }
        let mut data = vec![0u32; (bytes as usize).div_ceil(HEADER)];
        let capacity = data.len() * HEADER;
        let mut used = capacity as u32;
        let buffer = (!data.is_empty()).then(|| data.as_mut_ptr().cast());
        // SAFETY: `used` is writable and the optional aligned buffer contains `used` bytes.
        let status = unsafe {
            GetExtendedTcpTable(buffer, &mut used, false, family, TCP_TABLE_OWNER_PID_ALL, 0)
        };
        if status == ERROR_INSUFFICIENT_BUFFER.0 {
            if used <= bytes {
                return None;
            }
            bytes = used;
            continue;
        }
        if status != NO_ERROR.0 || capacity < HEADER || used as usize > capacity {
            return None;
        }
        let rows = data[0] as usize;
        if rows.checked_mul(size_of::<Row>())?.checked_add(HEADER)? > capacity {
            return None;
        }
        let start = data.as_ptr().cast::<u8>();
        return Some(
            (0..rows)
                .map(|i| {
                    // SAFETY: private callers only use OWNER_PID row POD types; length was checked.
                    unsafe {
                        start
                            .add(HEADER + i * size_of::<Row>())
                            .cast::<Row>()
                            .read_unaligned()
                    }
                })
                .collect(),
        );
    }
    None
}
