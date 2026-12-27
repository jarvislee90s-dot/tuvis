//! 只使用本次全新影子文件，复用生产事务。合成目标不传给真实开发发送入口。
use crate::{
    database::{
        connection::configure_managed_connection,
        dao::antigravity_control::{
            self as ledger,
            client::{self, Lease},
            NewAction, Reservation,
        },
    },
    monitor::{antigravity::transcript, hook_listener::view},
    remote::pairing,
    services::{
        antigravity_cli_setup as setup,
        antigravity_control::{
            evidence::{Target, Topology},
            peer::{Peer, PeerBinding, ProcessKey},
            receipt, transport, Operation,
        },
    },
    session::ProcessForm,
};
use rusqlite::{Connection, OpenFlags};
use std::{fs, path::Path};
const HOST: &str = "winflow-host";
const SID: &str = "agy:cli:100:17:a";
const IMAGE: [u8; 32] = [17; 32];

pub(super) fn open(dir: &Path) -> Connection {
    let path = dir.join("flow.db");
    assert_eq!(path.canonicalize().unwrap(), path);
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .unwrap();
    configure_managed_connection(&c).unwrap();
    c
}

fn device(c: &Connection, second: bool) -> (String, i64, i64) {
    let (id, row): (String, i64) = c
        .query_row(
            "SELECT id,rowid FROM remote_devices ORDER BY rowid LIMIT 1 OFFSET ?1",
            [second as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    (ledger::device_key(&id), ledger::grant(c, &id).unwrap(), row)
}

fn message(
    c: &Connection,
    dir: &Path,
    second: bool,
    action: &str,
    root: &str,
) -> (Target, NewAction) {
    let (device, pairing, _) = device(c, second);
    let image = fs::File::open(std::env::current_exe().unwrap()).unwrap();
    let mut binding = PeerBinding::fixture_with_stamp(
        crate::services::antigravity_quota::program_stamp(&image).unwrap(),
    );
    binding.config = dir.to_owned();
    let t = Target {
        peer: Peer {
            facts: Default::default(),
            binding,
            view: ProcessKey { pid: 17, born: 101 },
            service: ProcessKey { pid: 18, born: 100 },
            root: root.into(),
            cwd: dir.to_owned(),
        },
        program: IMAGE,
        workspace: [19; 32],
        order: 102,
        host: HOST.into(),
        device: device.clone(),
        pairing: pairing as u64,
        listener: 11,
        settings: 1,
        turn: "shadow".into(),
        object: None,
        launch: Topology::AutoStart,
        op: Operation::Send,
    };
    let (scope, view, fingerprint) = transport::binding(&t, "ping", &[], false);
    let a = NewAction {
        device,
        device_name: "shadow".into(),
        host: HOST.into(),
        action: action.into(),
        session: format!("agy:cli:100:17:{root}"),
        scope,
        view,
        kind: "send".into(),
        fingerprint,
        phase: "reserved".into(),
        created_ms: chrono::Utc::now().timestamp_millis(),
    };
    (t, a)
}

pub(super) fn prepare(dir: &Path) {
    fs::File::create_new(dir.join("flow.db")).unwrap();
    let c = open(dir);
    crate::database::schema::init(&c).unwrap();
    crate::database::migration::migrate(&c).unwrap();
    assert!(ledger::primary_start(&c).unwrap());
    ledger::listener_change(&c, 11, true).unwrap();
    c.execute("INSERT OR REPLACE INTO agent_tools(id,name,process_name,base_dir,enabled) VALUES('antigravity','fixture','fixture','',1)",[]).unwrap();
    c.execute(
        "INSERT OR REPLACE INTO settings(key,value) VALUES ('remote.host_id',?1)",
        [HOST],
    )
    .unwrap();
    for _ in 0..2 {
        let id = format!("winflow-{:032x}", rand::random::<u128>());
        pairing::persist_device(
            &c,
            &pairing::NewDevice {
                id: id.clone(),
                name: "fixture".into(),
                ua: id,
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap();
    }
    let (t, a) = message(&c, dir, false, "first", "a");
    setup::write_dev_grant(
        &c,
        &setup::DevTestGrant {
            device_key: t.device.clone(),
            host_id: HOST.into(),
            session_id: SID.into(),
            enabled: true,
            host_wide: false,
            updated_ms: chrono::Utc::now().timestamp_millis(),
        },
    )
    .unwrap();
    assert!(!setup::dev_authorized(&c, &device(&c, true).0, HOST, SID));
    let _fresh = transport::reserve_direct(&c, &a, &t).unwrap().unwrap();
    let path = dir.join("brain/a").join(transcript::LOG);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        "{\"step_index\":0,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"initial\"}\n",
    )
    .unwrap();
    let receipt = receipt::Target {
        dir,
        root: "a",
        form: ProcessForm::Cli,
        scope: &a.scope,
        view: &a.view,
    };
    assert!(
        receipt::begin_if(&c, (&a.device, HOST, &a.action), &receipt, true, |_| Ok(
            true
        ))
        .unwrap()
    );
    assert!(matches!(
        transport::reserve_direct(&c, &a, &t).unwrap(),
        Err(Reservation::Replay(_))
    ));
}

pub(super) fn arm(c: &Connection) -> Lease {
    let lease = client::current(c).unwrap().unwrap().0;
    let owner = view::process(std::process::id()).unwrap();
    let proof = ledger::digest("shadow", &[&lease.generation]);
    let tx = c.unchecked_transaction().unwrap();
    assert!(lease.arm(&tx, &proof, owner.pid, owner.born).unwrap());
    tx.commit().unwrap();
    lease
}
pub(super) fn consume(c: &Connection, lease: &Lease) {
    let owner = view::process(std::process::id()).unwrap();
    let proof = ledger::digest("shadow", &[&lease.generation]);
    assert!(lease
        .consume(c, &proof, owner.born, &IMAGE, device(c, false).2)
        .unwrap());
    assert!(lease
        .consume(c, &proof, owner.born, &IMAGE, device(c, false).2)
        .is_err());
}

pub(super) fn recover(dir: &Path, mode: &str) -> Lease {
    let c = open(dir);
    let (old, pid, born, safe) = client::current(&c).unwrap().unwrap();
    assert_eq!(safe, mode == "before");
    assert_eq!(pid.is_some(), mode == "running");
    assert_eq!(born.is_some(), mode == "running");
    assert!(ledger::primary_start(&c).unwrap());
    if safe {
        assert!(!client::busy(&c).unwrap());
        assert_eq!(old.verdict(&c).unwrap().unwrap().0, "notCreated");
    } else {
        assert_eq!(
            client::current(&c).unwrap().unwrap().0.generation,
            old.generation
        );
        assert!(!old.reconcile_owner_exited(&c).unwrap());
        for other in [false, true] {
            for root in ["a", "b"] {
                let (t, a) = message(&c, dir, other, "blocked", root);
                assert!(matches!(
                    transport::reserve_direct(&c, &a, &t).unwrap(),
                    Err(Reservation::Busy)
                ));
            }
        }
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM agy_actions", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    old
}

pub(super) fn check_late(dir: &Path, old: &Lease) {
    let c = open(dir);
    assert!(!client::busy(&c).unwrap());
    let (t, a) = message(&c, dir, true, "next", "b");
    let _fresh = transport::reserve_direct(&c, &a, &t).unwrap().unwrap();
    let next = client::current(&c).unwrap().unwrap().0;
    assert_ne!(next.generation, old.generation);
    let tx = c.unchecked_transaction().unwrap();
    assert!(!old.complete(&tx, "natural", None, None, false).unwrap());
    assert_eq!(
        client::current(&tx).unwrap().unwrap().0.generation,
        next.generation
    );
    assert!(next.complete(&tx, "notCreated", None, None, false).unwrap());
    tx.commit().unwrap();
}
