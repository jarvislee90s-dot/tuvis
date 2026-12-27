//! 浏览器和真实外部测试程序只通过单次管道、隔离文件屏障通信。
use super::*;

pub(super) static SETTLED: AtomicUsize = AtomicUsize::new(0);
pub(crate) fn selected() -> bool {
    env::var("R6_BROWSER").as_deref() == Ok("whole")
        && env::var("R6_CLIENT_CASE").as_deref() == Ok("b14-whole")
        && env::var("R6_CHILD").as_deref() == Ok("two_roots")
}
pub(crate) fn allowed(root: &str, body: &str) -> bool {
    let Some(s) = SHADOW.get() else { return false };
    selected()
        && s.case == ShadowCase::TwoRoots
        && root == "window-a"
        && matches!(
            (SETTLED.load(Ordering::SeqCst), body),
            (0, "r6-a-1") | (1, "r6-a-2")
        )
        && env::current_exe().is_ok_and(|p| p == s.home.join(".local/bin/agy"))
        && env::current_dir().is_ok_and(|p| p == s.home)
}
pub(crate) fn supervisor(root: &str, body: &str, parent: u32, home: &Path) -> bool {
    selected()
        && root == "window-a"
        && home.parent().and_then(Path::parent) == env::temp_dir().canonicalize().ok().as_deref()
        && fs::read_to_string(home.join("whole.parent")).is_ok_and(|p| p == parent.to_string())
        && match body {
            "r6-a-1" => !home.join("whole.starts").exists(),
            "r6-a-2" => home.join("settled-1").is_file() && !home.join("settled-2").exists(),
            _ => false,
        }
}
fn record(root: &str) -> PathBuf {
    shadow()
        .home
        .join(".gemini/antigravity-cli/brain")
        .join(root)
        .join(transcript::LOG)
}
pub(super) struct Proof {
    b: Vec<u8>,
    a: Vec<u8>,
    ids: Vec<String>,
    live: Option<(u32, u64)>,
}
impl Proof {
    pub(super) fn new() -> Self {
        fs::write(
            shadow().home.join("whole.parent"),
            std::process::id().to_string(),
        )
        .unwrap();
        Self {
            a: fs::read(record("window-a")).unwrap(),
            b: fs::read(record("window-b")).unwrap(),
            ids: vec![],
            live: None,
        }
    }
    pub(super) async fn exchange(
        &mut self,
        line: &str,
        sid: &str,
        host: &str,
        device: &str,
    ) -> Value {
        let mut parts = line.splitn(3, ':');
        let step = parts.next().unwrap();
        let n = parts.next().unwrap().parse::<usize>().unwrap();
        let id = parts.next().unwrap();
        assert!(matches!(n, 1 | 2) && n == SETTLED.load(Ordering::SeqCst) + 1 && !id.is_empty());
        let s = shadow();
        let actor = ledger::device_key(device);
        let starts = || {
            fs::read_to_string(s.home.join("whole.starts"))
                .unwrap_or_default()
                .lines()
                .map(|p| p.parse::<u32>().unwrap())
                .collect::<Vec<_>>()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        if step == "release" {
            assert!(
                self.live.is_none() && self.ids.len() + 1 == n && !self.ids.iter().any(|x| x == id)
            );
            self.ids.push(id.into());
            loop {
                let running: Option<(u32, i64)> = {
                    let c = DB.lock().unwrap();
                    assert!(c.query_row("SELECT EXISTS(SELECT 1 FROM agy_actions a JOIN agy_http_actions h USING(device,host,action) WHERE a.device=?1 AND a.host=?2 AND a.action=?3 AND a.session=?4 AND a.kind='send')",rusqlite::params![actor,host,id,sid],|r|r.get::<_,bool>(0)).unwrap());
                    use rusqlite::OptionalExtension;
                    c.query_row("SELECT pid,born FROM agy_client_lease WHERE action=?1 AND consumed=1 AND phase='running'",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional().unwrap()
                };
                if let Some((pid, born)) = running {
                    let pids = starts();
                    if pids.len() == n {
                        assert!(
                            pids[n - 1] == pid
                                && view::process(pid).is_some_and(|p| p.born == born as u64
                                    && p.exe == s.home.join(".local/bin/agy"))
                        );
                        self.live = Some((pid, born as u64));
                        break;
                    }
                }
                assert!(Instant::now() < deadline, "未见原动作客户端");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            println!("R6|b14.action.{n}.registered.running");
            fs::write(s.home.join(format!("release-{n}")), []).unwrap();
            while !s.home.join(format!("written-{n}")).exists() {
                assert!(Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            publish_frame("window-a", "idle");
            return json!({"released":n});
        }
        assert!(step == "settled" && self.ids[n - 1] == id);
        let (pid, born) = self.live.take().unwrap();
        loop {
            let finished = {
                let c = DB.lock().unwrap();
                let count = |sql| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap() as usize;
                assert_eq!(count("SELECT COUNT(*) FROM agy_actions"), n);
                assert_eq!(count("SELECT COUNT(*) FROM agy_http_actions"), n);
                assert_eq!(count("SELECT COUNT(*) FROM agy_actions WHERE phase='observed' AND reason='manualConfirm'"),n);
                count("SELECT COUNT(*) FROM agy_send_holds")==0 && !ledger::client::busy(&c).unwrap()
                    && count("SELECT COUNT(*) FROM agy_client_history")==n
                    && c.query_row("SELECT EXISTS(SELECT 1 FROM agy_client_history WHERE action=?1 AND device=?2 AND host=?3 AND pid=?4 AND born=?5 AND verdict='natural' AND stopped=0)",rusqlite::params![id,actor,host,pid,born as i64],|r|r.get::<_,bool>(0)).unwrap()
            };
            if finished
                && !transport::permit_busy_for(&actor)
                && !view::process(pid).is_some_and(|p| p.born == born)
            {
                break;
            }
            assert!(Instant::now() < deadline, "未见原进程退出或仍有租约");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let a = fs::read(record("window-a")).unwrap();
        assert!(a.starts_with(&self.a) && self.b == fs::read(record("window-b")).unwrap());
        let rows = std::str::from_utf8(&a[self.a.len()..])
            .unwrap()
            .lines()
            .map(|row| serde_json::from_str::<Value>(row).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 2 * n);
        for (index, row) in rows.iter().enumerate() {
            let seq = index / 2 + 1;
            let (kind, text) = if index % 2 == 0 {
                ("USER_INPUT", format!("r6-a-{seq}"))
            } else {
                ("PLANNER_RESPONSE", format!("r6-answer-{seq}"))
            };
            assert!(
                row["conversation_id"] == "window-a"
                    && row["type"] == kind
                    && row["content"] == text
                    && row["step_index"] == index + 2
            );
        }
        assert_eq!(starts().len(), n);
        let cards = board().data.sessions.len();
        assert_eq!(cards, 2);
        fs::write(s.home.join(format!("settled-{n}")), []).unwrap();
        SETTLED.store(n, Ordering::SeqCst);
        println!("R6|b14.action.{n}.observed.manual-confirm.natural.exit.inputs{n}.answers{n}.B0.holds0.leases0");
        json!({"actionId":id,"started":starts().len(),"exited":n,"active":0,"holds":0,"leases":0,"addedInputs":rows.len()/2,"addedAnswers":rows.len()/2,"bDelta":0,"cards":cards,"peak":1})
    }
}
