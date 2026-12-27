//! 只核实本次已绑定的监听端。遗漏任何一侧的连接、动作中途换代、
//! 在场客户端没有可核实的当前根，均不得解释为只有一个窗口。
use super::{platform, Peer};
use crate::{
    adapter::antigravity::launch,
    monitor::{
        antigravity::statusline::{competing_owner, live_sample, ViewSample},
        hook_listener::{default_events_dir, view},
    },
    services::antigravity_control::trace::{Outcome, Trace},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
};

#[derive(Default)]
pub(super) struct Connections {
    listeners: BTreeSet<u32>,
    accepted: BTreeSet<(u32, SocketAddr)>,
    clients: BTreeMap<SocketAddr, u32>,
}

impl Connections {
    pub(super) fn add(
        &mut self,
        addr: SocketAddr,
        pid: u32,
        local: SocketAddr,
        remote: Option<SocketAddr>,
    ) -> Option<()> {
        if local != addr && remote != Some(addr) {
            return Some(());
        }
        if pid == 0 {
            return None;
        }
        let Some(remote) = remote else {
            self.listeners.insert(pid);
            return Some(());
        };
        if local == remote
            || local.port() == 0
            || remote.port() == 0
            || !local.ip().is_loopback()
            || !remote.ip().is_loopback()
            || local.is_ipv4() != remote.is_ipv4()
        {
            return None;
        }
        if local == addr {
            self.accepted.insert((pid, remote));
        } else if self
            .clients
            .insert(local, pid)
            .is_some_and(|other| other != pid)
        {
            return None;
        }
        Some(())
    }

    fn owners(self, server: u32, window: u32) -> Option<BTreeSet<u32>> {
        self.complete(server)
            .filter(|owners| owners.contains(&window))
    }

    pub(super) fn complete(self, server: u32) -> Option<BTreeSet<u32>> {
        if self.listeners != BTreeSet::from([server])
            || self.accepted.len() != self.clients.len()
            || self
                .clients
                .keys()
                .any(|local| !self.accepted.contains(&(server, *local)))
        {
            return None;
        }
        let owners: BTreeSet<_> = self.clients.into_values().collect();
        (!owners.contains(&server)).then_some(owners)
    }
}

fn observed<T>(node: &'static str, result: Result<T, &'static str>) -> Result<T, &'static str> {
    let span = Trace::current().begin(node);
    match &result {
        Ok(_) => span.ok(),
        Err(reason) => span.end(Outcome::Blocked, reason),
    }
    result
}

async fn connected(peer: &Peer) -> Result<BTreeSet<u32>, &'static str> {
    let span = Trace::current().begin("A2.01");
    let owners = platform::connections_at(peer.binding.addr)
        .await
        .and_then(|all| all.owners(peer.service.pid, peer.view.pid))
        .filter(|_| view::process(peer.service.pid).is_some_and(|p| p.born == peer.service.born));
    match owners {
        Some(owners) => {
            span.ok();
            Ok(owners)
        }
        None => {
            span.end(Outcome::Unknown, "scan_incomplete");
            Err("scan_incomplete")
        }
    }
}

async fn sample(
    peer: &Peer,
    pid: u32,
) -> Result<(u64, launch::Launch, Option<ViewSample>), &'static str> {
    let p = observed(
        "A2.02",
        view::process(pid)
            .filter(|p| pid != peer.view.pid || p.born == peer.view.born)
            .ok_or("birth_changed"),
    )?;
    let kind = launch::connected_launch(pid, p.born).ok_or("scan_incomplete")?;
    if kind == launch::Launch::DeliveryShape
        && pid != peer.view.pid
        && launch::is_exact_delivery(pid, p.born)
        && crate::services::antigravity_quota::VerifiedCli::pin(p.exe.clone())
            .is_ok_and(|cli| cli.stamp == peer.binding.installed)
        && view::process(pid).as_ref() == Some(&p)
    {
        return Ok((p.born, kind, None));
    }
    if matches!(kind, launch::Launch::Settings { .. }) {
        // 文件覆盖不能证明程序或配置根。异窗须有本代映像与活帧，不能按 argv 跳过。
        let cli = crate::services::antigravity_quota::VerifiedCli::pin(p.exe.clone())
            .map_err(|_| "scan_incomplete")?;
        if cli.stamp != peer.binding.installed
            || platform::mapped(pid, &cli).await.is_none()
            || !cli.still_current()
            || view::process(pid).as_ref() != Some(&p)
        {
            return Err("scan_incomplete");
        }
    }
    if !matches!(
        kind,
        launch::Launch::Default
            | launch::Launch::Shared
            | launch::Launch::AgentView
            | launch::Launch::Settings { .. }
    ) {
        return Err("scan_incomplete");
    }
    let sample = observed(
        "A2.03",
        live_sample(&default_events_dir(), pid, view::seconds(p.born))
            .ok()
            .filter(|s| {
                s.view.born == p.born
                    && (pid != peer.view.pid || s.view.frame.conversation_id == peer.root)
            })
            .ok_or("root_changed"),
    )?;
    if competing_owner(
        &sample.view,
        &peer.root,
        peer.view.pid,
        Some(peer.view.born),
    ) {
        return Err("multiple_owners");
    }
    Ok((p.born, kind, Some(sample)))
}

async fn verify(
    peer: &Peer,
    initial: &ViewSample,
) -> Result<(ViewSample, launch::Launch), &'static str> {
    let clients = connected(peer).await?;
    let mut before = BTreeMap::new();
    for &pid in &clients {
        before.insert(pid, sample(peer, pid).await?);
    }
    if connected(peer).await? != clients {
        return Err("scan_incomplete");
    }
    let mut target = None;
    for (pid, (born, kind, first)) in before {
        let (after_born, after_kind, last) = sample(peer, pid).await?;
        if kind != after_kind {
            return Err("root_changed");
        }
        if after_born != born {
            return Err("birth_changed");
        }
        match (first, last) {
            (None, None) => continue,
            (Some(a), Some(b)) if follows(&a, &b) => {
                if pid == peer.view.pid && follows(initial, &a) {
                    target = Some((b, kind));
                } else if pid != peer.view.pid
                    && (a
                        .source_order
                        .is_none_or(|order| !peer.accepts_order(order))
                        || a.view.frame.ts > chrono::Utc::now().timestamp()
                        || b.install_epoch.is_none()
                        || b.install_epoch != initial.install_epoch
                        || b.config_root.is_none()
                        || b.config_root != initial.config_root
                        || !b
                            .source_order
                            .is_some_and(|order| peer.accepts_order(order))
                        || b.view.frame.ts > chrono::Utc::now().timestamp())
                {
                    // 只影响本次唯一性证明，不撤销另一窗的正文或重连观测。
                    return Err("scan_incomplete");
                }
            }
            _ => return Err("root_changed"),
        }
    }
    target.ok_or("root_changed")
}

fn follows(a: &ViewSample, b: &ViewSample) -> bool {
    a.view.same_window(&b.view)
        && (b.view.order > a.view.order || a == b)
        && b.source_order >= a.source_order
        && a.install_epoch == b.install_epoch
        && a.config_root == b.config_root
}

pub(crate) async fn unique_owner(
    peer: &Peer,
    initial: &ViewSample,
) -> Result<(ViewSample, launch::Launch), &'static str> {
    let span = Trace::current().begin("A2.04");
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), verify(peer, initial))
        .await
        .unwrap_or(Err("scan_incomplete"));
    match &result {
        Ok(_) => span.ok(),
        Err(reason) => span.end(Outcome::Blocked, reason),
    }
    result
}

/// 已批准交接的单一回环服务。仅取原有双向连接快照，不接触其它服务。
pub(crate) async fn delivery_peers(
    addr: SocketAddr,
    server: u32,
    window: u32,
) -> Option<BTreeSet<u32>> {
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return None;
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        platform::connections_at(addr),
    )
    .await
    .ok()??
    .owners(server, window)
}
