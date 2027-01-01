//! 原 macOS 逐窗测试的服务侧协议实现。服务进程独立于 libtest，
//! 仍直接持有 TCP 监听、实际 acceptor 和 Unix bridge 连接。
use std::fs;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
    Json,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;

use crate::data::{e2_item, inbox_attachment_item, CREATED_SID, SID};

async fn until(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(12), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("fixture did not reach checkpoint");
}

// 保持与 macos_m4_n4::process_start_ms_sysinfo 同源整秒身份口径。
fn process_start_ms_sysinfo(pid: u32) -> Option<i64> {
    let spid = sysinfo::Pid::from_u32(pid);
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
    let secs = i64::try_from(sys.process(spid)?.start_time()).ok()?;
    (secs > 0).then(|| secs * 1000)
}

pub(crate) async fn service(root: PathBuf) {
    assert_eq!(std::env::current_exe().unwrap(), root.join("opencode"));
    assert_eq!(std::env::current_dir().unwrap(), root);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let pid = std::process::id();
    let primary = if root.join("created-session").exists() {
        CREATED_SID
    } else {
        SID
    };
    let project = root.join("project");
    let input = root.join("service.json");
    fs::write(
        &input,
        json!({"pid":pid,"id":"r3-physical-service","version":"2.6.6",
        "url":endpoint,"password":"fixture","startedAt":process_start_ms_sysinfo(pid).unwrap()})
        .to_string(),
    )
    .unwrap();
    let bridge = root.join("bridge/bridge.json");
    until(|| bridge.exists()).await;
    let conf: Value = serde_json::from_slice(&fs::read(bridge).unwrap()).unwrap();
    let stream = UnixStream::connect(conf["socket"].as_str().unwrap())
        .await
        .unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    write.write_all(format!("{}\n",json!({"type":"hello","protocol":2,"token":conf["token"],"incarnation":"scope-test","location":project})).as_bytes()).await.unwrap();
    let prepare: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    write
        .write_all(format!("{}\n", json!({"type":"ready","nonce":prepare["nonce"]})).as_bytes())
        .await
        .unwrap();
    let ack: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(ack["type"], "registered");
    let bridge_project = project.canonicalize().unwrap();
    let barrier = root.clone();
    tokio::spawn(async move {
        while let Some(line) = lines.next_line().await.unwrap() {
            let q: Value = serde_json::from_str(&line).unwrap();
            if barrier.join("hold-confirm").exists() {
                fs::write(barrier.join("confirm-entered"), "").unwrap();
                until(|| !barrier.join("hold-confirm").exists()).await;
            }
            let sid =
                if q["sessionID"] == "ses_queue_other" && barrier.join("third-session").exists() {
                    "ses_queue_other"
                } else {
                    primary
                };
            let result = json!({"type":"confirm_session_result","requestId":q["requestId"],
                "ok":q["sessionID"]==sid && q["directory"]==bridge_project.to_string_lossy().as_ref(),
                "session":{"id":sid,"directory":bridge_project}});
            write
                .write_all(format!("{result}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    // 第二个真实监听端点用于同服务 PID、同 boot 切换连接的反例。
    let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fs::write(
        root.join("alternate-port"),
        second.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = second.accept().await {
            held.push(stream);
        }
    });
    let clients = Arc::new(StdMutex::new(std::collections::HashSet::new()));
    let sealed_inbox_peers = Arc::new(StdMutex::new(std::collections::HashSet::new()));
    let app = axum::Router::new().fallback(move |ConnectInfo(remote):ConnectInfo<SocketAddr>, req:Request<Body>| {
        let root=root.clone();
        let endpoint=endpoint.clone();
        let project=project.clone();
        let clients=clients.clone();
        let sealed_inbox_peers=sealed_inbox_peers.clone();
        async move {
            use axum::response::IntoResponse;
            let path=req.uri().path().to_string();
            if path=="/api/session/ses_r3_scope/message" && root.join("long-history").exists() {
                let args:std::collections::HashMap<_,_>=url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes()).into_owned().collect();
                let mut rows:Vec<Value>=serde_json::from_slice(&fs::read(root.join("long-history")).unwrap()).unwrap();
                let sent:Value=serde_json::from_slice(&fs::read(root.join("sent")).unwrap()).unwrap();
                if !rows.iter().any(|r|r["id"]==sent["id"]){rows.push(sent);}
                if args.get("order").is_some_and(|o|o=="desc"){rows.reverse();}
                let start=args.get("cursor").map_or(0,|s|s.parse::<usize>().unwrap());
                assert_eq!(args["limit"],"20");
                if start==0 {assert!(args.contains_key("order"));}else{assert!(!args.contains_key("order"));}
                if start==rows.len() {
                    if root.join("no-tail").exists(){return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                    return Json(json!({"data":[],"cursor":{"previous":null,"next":null}})).into_response();
                }
                let end=rows.len().min(start+20);
                return Json(json!({"data":&rows[start..end],"cursor":{"previous":format!("prev{start}"),"next":end.to_string()}})).into_response();
            }
            if sealed_inbox_peers.lock().unwrap().contains(&remote) {
                let mut file=fs::OpenOptions::new().create(true).append(true).open(root.join("sealed-inbox-trace")).unwrap();
                writeln!(file,"{} {}",req.method(),path.rsplit('/').next().unwrap()).unwrap();
                let change=fs::read_to_string(root.join("sealed-inbox-case")).unwrap();
                if path.ends_with("/ses_r3_scope") && change.starts_with("error-") {
                    let mut data=json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{"idle":1700000000000_i64}});
                    if change=="error-body"{data["error"]=json!({"kind":"denied"});}
                    let error=if change=="error-envelope"{json!("denied")}else{Value::Null};
                    return Json(json!({"error":error,"data":data})).into_response();
                }
                if path.ends_with("/message") {
                    let query=req.uri().query().unwrap_or_default();
                    assert!(query.contains("limit=20") && query.contains("order=desc"));
                    if change=="denied" {return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                }
                if path.ends_with("/inbox") && change=="file" {
                    let mut changed=inbox_attachment_item();
                    changed["payload"]["files"][0]["data"]=json!("ZGVm");
                    return Json(json!({"data":[changed]})).into_response();
                }
                if path.ends_with("/ses_r3_scope") && change=="busy" {
                    return Json(json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{"busy":200}})).into_response();
                }
            }
            if path=="/api/session/ses_r3_scope" && root.join("inbox-session-error").exists(){
                let mode=fs::read_to_string(root.join("inbox-session-error")).unwrap();
                let mut data=json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{"idle":1700000000000_i64}});
                if mode=="body"{data["error"]=json!("denied");}
                let error=if mode=="envelope"{json!({"code":"denied"})}else{Value::Null};
                return Json(json!({"error":error,"data":data})).into_response();
            }
            if path=="/api/info" && root.join("after-log").exists() && fs::remove_file(root.join("hold-next-final-info")).is_ok(){
                fs::write(root.join("e2-info-paused"),"").unwrap();
                until(||root.join("resume-e2-info").exists()).await;
            }
            if root.join("deleted").exists() {
                let bad=fs::read_to_string(root.join("bad-readback")).unwrap_or_default();
                if bad=="conflicting-pair" {
                    if path.ends_with("/message"){return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                    if path.ends_with("/inbox"){return Json(json!({"data":[e2_item()]})).into_response();}
                }
                if bad=="late-inbox-error" && path.ends_with("/inbox") && root.join("saw-recent").exists(){
                    return Json(json!({"error":"denied","data":[]})).into_response();
                }
                if path.ends_with("/message"){
                    let desc=req.uri().query().unwrap_or_default().contains("order=desc");
                    if desc {fs::write(root.join("saw-recent"),"").unwrap();}
                    let row=json!({"id":"msg_e2","type":"user","time":{"created":1},"text":"current"});
                    if bad=="denied-with-data" {return Json(json!({"error":"denied","data":[row]})).into_response();}
                    if bad=="wrong-sid" {return Json(json!({"sessionID":"ses_other","data":[row]})).into_response();}
                    if bad=="wrong-row" {return Json(json!({"data":[{"sessionID":"ses_other","id":"msg_e2","type":"user","text":"other"}]})).into_response();}
                    if bad.starts_with("later-page-"){
                        if desc{return Json(json!({"data":[]})).into_response();}
                        if req.uri().query().unwrap_or_default().contains("cursor="){
                            fs::write(root.join("reached-bad-page"),"").unwrap();
                            return match bad.as_str(){
                                "later-page-unauthorized"=>StatusCode::UNAUTHORIZED.into_response(),
                                "later-page-object"=>Json(json!({"data":{"id":"msg_e2"}})).into_response(),
                                _=>Json(json!({"error":"denied"})).into_response(),
                            };
                        }
                        let mut first=json!({"data":[row],"cursor":{"previous":null,"next":"next"}});
                        if bad=="later-page-no-proof" {first["error"]=json!("denied");}
                        if bad=="later-page-conflict" {first["data"][0]["type"]=json!("system");}
                        return Json(first).into_response();
                    }
                    if bad=="partial-delivery" {
                        if req.uri().query().unwrap_or_default().contains("cursor=") {return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                        return Json(json!({"data":[row],"cursor":{"previous":null,"next":"again"}})).into_response();
                    }
                }
                if path.ends_with("/inbox") && bad=="inbox" {return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                if path.ends_with("/inbox") && bad=="inbox-error" {return Json(json!({"error":"denied","data":[]})).into_response();}
                if path.ends_with("/inbox") && bad=="non-user" {return Json(json!({"data":[{"id":"msg_e2","type":"synthetic","delivery":"queue"}]})).into_response();}
                if path.ends_with("/inbox") && bad=="reused" {return Json(json!({"data":[{"id":"msg_e2","type":"user","text":"replacement","delivery":"queue"}]})).into_response();}
                if path.ends_with("/message") && bad=="message" {return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                if path.ends_with("/message") && bad=="message-error" {return Json(json!({"error":"denied","data":[]})).into_response();}
                if path.ends_with("/message") && (bad=="delivered" || (bad=="latest" && req.uri().query().unwrap_or_default().contains("order=desc"))) {return Json(json!({"data":[{"id":"msg_e2","type":"user","text":"current"}]})).into_response();}
            }
            if path=="/api/session/ses_r3_scope/message" && root.join("deny-view-messages").exists() {
                fs::write(root.join("view-denied"),"").unwrap();
                return StatusCode::UNAUTHORIZED.into_response();
            }
            if primary==CREATED_SID && path==format!("/api/session/{CREATED_SID}") && req.method()=="GET" {
                let idle=if root.join("idle").exists(){100}else{0};
                let mut data=json!({"id":primary,"projectID":"prj-scope","location":{"directory":project},"time":{"busy":100,"idle":idle}});
                if let Ok(correlation)=fs::read_to_string(root.join("created-session")){
                    if correlation!="missing" { data["metadata"]=json!({"tuvisCreateRequest":correlation}); }
                }
                if fs::remove_file(root.join("no-read-once")).is_ok(){
                    fs::write(root.join("unavailable-first"),"").unwrap();
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                if fs::remove_file(root.join("remove-link-once")).is_ok(){
                    data.as_object_mut().unwrap().remove("metadata");
                    fs::write(root.join("changed-link"),"").unwrap();
                }
                if fs::remove_file(root.join("change-link-once")).is_ok(){
                    data["metadata"]=json!({"tuvisCreateRequest":"another"});
                    fs::write(root.join("changed-link"),"").unwrap();
                }
                if fs::remove_file(root.join("change-project-once")).is_ok(){
                    data["projectID"]=json!("prj-other");
                    fs::write(root.join("changed-project"),"").unwrap();
                }
                return Json(json!({"data":data})).into_response();
            }
            let path=if primary==CREATED_SID && path==format!("/api/session/{CREATED_SID}/message") {
                format!("/api/session/{SID}/message")
            }else{path};
            if path=="/api/event" && root.join("inbox-stream").exists() {
                use futures::StreamExt;
                let mode=fs::read_to_string(root.join("inbox-stream")).unwrap();
                let mut event=json!({"type":"session.inbox.cancelled","id":"evt_current","created":123,
                    "durable":{"aggregateID":SID,"seq":8,"version":1},"location":{"directory":project},
                    "data":{"sessionID":SID,"inboxID":"msg_e2"}});
                let base=fs::read_to_string(root.join("base-seq")).ok().and_then(|s|s.parse::<u64>().ok()).unwrap_or(7);
                event["durable"]["seq"]=json!(base+1);
                event["id"]=json!(format!("evt_current_{base}"));
                if mode=="old" || mode=="replay-old" {event["durable"]["seq"]=json!(7);}
                if mode=="gap" {event["durable"]["seq"]=json!(base+2);}
                if mode=="after" {event["id"]=json!("evt_delayed");}
                if mode=="other" {event["data"]["inboxID"]=json!("msg_other");}
                let mut hello="data: {\"type\":\"server.connected\",\"data\":{},\"id\":\"evt_start\"}\n\n".to_owned();
                let foreign=|id:&str|format!("data: {}\n\n",json!({"type":"session.text.started","id":id,"created":100,
                    "durable":{"aggregateID":"ses_other","version":1,"seq":22},"data":{"sessionID":"ses_other"}}));
                if mode=="after" {hello.push_str(&foreign("evt_foreign1"));}
                if mode=="old" {hello.push_str(&format!("data: {event}\n\n"));}
                fs::write(root.join("watch-open"),"").unwrap();
                let stream=futures::stream::once(async move{Ok::<_,std::io::Error>(hello)})
                    .chain(futures::stream::once(async move{
                        until(||root.join("deleted").exists()).await;
                        if mode=="old" {return std::future::pending().await;}
                        if mode=="after" {tokio::time::sleep(Duration::from_millis(75)).await;}
                        if mode=="disconnect" {return Err(std::io::Error::other("closed"));}
                        if mode=="after" {return Ok(format!("{}data: {event}\n\n{}",foreign("evt_foreign2"),foreign("evt_foreign3")));}
                        let extra=if mode=="repeat"{format!("data: {event}\n\n")}else{String::new()};
                        Ok(format!("data: {event}\n\n{extra}"))
                    })).chain(futures::stream::pending());
                return ([(axum::http::header::CONTENT_TYPE,"text/event-stream")],Body::from_stream(stream)).into_response();
            }
            if path=="/api/experimental/session/ses_r3_scope/log" {
                assert_eq!(req.method(),"GET");
                assert_eq!(req.uri().query(),Some("follow=false"));
                let base=fs::read_to_string(root.join("base-seq")).ok().and_then(|s|s.parse::<u64>().ok()).unwrap_or(7);
                let seq=if root.join("deleted").exists(){
                    fs::write(root.join("after-log"),"").unwrap();
                    if root.join("log-moved").exists(){base+2}else{base+1}
                }else{
                    fs::write(root.join("before-log"),"").unwrap();
                    base
                };
                let v=json!({"type":"log.synced","aggregateID":SID,"seq":seq});
                return ([(axum::http::header::CONTENT_TYPE,"text/event-stream")],format!("data: {v}\n\n")).into_response();
            }
            if path=="/api/event" && root.join("idle-watch").exists() {
                fs::write(root.join("watch-open"),"").unwrap();
                let stream=futures::stream::unfold(root,|root|async move {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    let line=if fs::remove_file(root.join("event-once")).is_ok() {
                        "data: {}\n\n"
                    } else {
                        ": keepalive\n\n"
                    };
                    Some((Ok::<_,std::io::Error>(line),root))
                });
                return ([(axum::http::header::CONTENT_TYPE,"text/event-stream")],Body::from_stream(stream)).into_response();
            }
            if path=="/api/session/ses_r3_scope" && root.join("hold-session-read").exists() {
                fs::write(root.join("session-read-entered"),"").unwrap();
                until(|| !root.join("hold-session-read").exists()).await;
            }
            if path=="/api/session/ses_r3_scope" && root.join("watch-open").exists() {
                fs::write(root.join("watch-read"),"").unwrap();
            }
            let project=if root.join("alias-swap").exists(){project.canonicalize().unwrap()}else{project};
            let mode=fs::read_to_string(root.join("resolved")).unwrap_or_default();
            if path=="/api/event" && !mode.is_empty() && mode!="missing" {
                use futures::StreamExt;
                let mut event=json!({"type":"permission.replied","id":"evt_1","location":{"directory":project},
                    "data":{"sessionID":SID,"requestID":"perm-scope","reply":"once"}});
                match mode.as_str(){
                    "reject"|"opposite"=>event["data"]["reply"]=json!("reject"),
                    "always"|"old"|"partial"|"project"|"action"|"broader"|"saved_before_failed"|"unrelated"|"seal_save"=>event["data"]["reply"]=json!("always"),
                    "foreign"=>event["location"]["directory"]=json!(root),
                    "session"=>event["data"]["sessionID"]=json!("other"),
                    "request"=>event["data"]["requestID"]=json!("other"),
                    _=>{}
                }
                let early=match mode.as_str(){
                    "early"=>format!("data: {event}\n\n"),
                    "half"=>"data: {\"type\":\"other".to_string(),
                    "invalid"=>"data: {bad}\n\n".to_string(),
                    "pre_other"=>format!("data: {}\n\n",json!({"type":"permission.replied","id":"evt_other","location":{"directory":project},"data":{"sessionID":"other","requestID":"perm-scope","reply":"reject"}})),
                    "over"=>format!("data: {}\n\n","a".repeat(300*1024)),
                    "asked"=>format!("data: {}\n\n",json!({"type":"permission.asked","id":"evt_2","location":{"directory":project},"data":{"sessionID":SID,"id":"perm-scope","save":["*"]}})),
                    _=>String::new()
                };
                let mut later=event.clone();
                if mode=="late_conflict" {later["id"]=json!("evt_2");later["data"]["reply"]=json!("reject");}
                let late_mode=mode.clone();
                let hello=format!("data: {{\"type\":\"server.connected\"}}\n\n{early}");
                let stream=futures::stream::once(async move{Ok::<_,std::io::Error>(hello)})
                    .chain(futures::stream::once(async move {
                        if mode=="preclose" {tokio::time::sleep(std::time::Duration::from_millis(5)).await;return Err(std::io::Error::other("before claim"));}
                        while !root.join("payload").exists() {tokio::time::sleep(std::time::Duration::from_millis(3)).await;}
                        if mode=="disconnect" {return Err(std::io::Error::other("closed"));}
                        if mode=="deadline"{tokio::time::sleep(std::time::Duration::from_millis(900)).await;}
                        if mode=="after"{tokio::time::sleep(std::time::Duration::from_millis(70)).await;}
                        let extra=if mode=="replay"{format!("data: {event}\n\n")}else{String::new()};
                        Ok(format!("data: {event}\n\n{extra}"))
                    })).chain(futures::stream::once(async move {
                        if !late_mode.starts_with("late_") {return std::future::pending().await;}
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        if late_mode=="late_close"{return Err(std::io::Error::other("delayed close"));}
                        Ok(format!("data: {later}\n\n"))
                    })).chain(futures::stream::pending());
                return ([(axum::http::header::CONTENT_TYPE,"text/event-stream")],Body::from_stream(stream)).into_response();
            }
            if path=="/api/permission/saved" && matches!(mode.as_str(),"broader"|"unrelated"|"saved_before_failed") {
                let mut data=vec![];
                if mode=="unrelated"{data.push(json!({"projectID":"prj-scope","action":"read","resource":"old-file"}));}
                if root.join("payload").exists(){
                    data.push(json!({"projectID":"prj-scope","action":"read","resource":"fixture"}));
                    if mode=="broader"{data.push(json!({"projectID":"prj-scope","action":"read","resource":"*"}));}
                } else if mode=="saved_before_failed"{return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                return Json(json!({"data":data})).into_response();
            }
            if path=="/api/permission/saved" && (mode=="old" || (matches!(mode.as_str(),"always"|"partial"|"project"|"action") && root.join("payload").exists())) {
                let rule_project=if mode=="project" {"prj-other"} else {"prj-scope"};
                let action=if mode=="action" {"other"} else {"read"};
                return Json(json!({"data":[{"id":"rule1","projectID":rule_project,"action":action,"resource":"fixture"}]})).into_response();
            }
            if path == "/openapi.json" && root.join("fail-contract").exists() && root.join("seen-contract").exists() {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if path == "/openapi.json" && root.join("hold-second-contract").exists() && root.join("seen-contract").exists()
                && !(root.join("hold-one-contract").exists() && root.join("second-contract-entered").exists()) {
                fs::write(root.join("second-contract-entered"),"").unwrap();
                until(|| !root.join("hold-second-contract").exists()).await;
            }
            if path == "/openapi.json" && root.join("hold-third-contract").exists() && !root.join("third-contract-entered").exists() && root.join("seen-contract").exists() {
                if root.join("seen-second-contract").exists() {
                    fs::write(root.join("third-contract-entered"),"").unwrap();
                    until(|| !root.join("hold-third-contract").exists()).await;
                } else {
                    fs::write(root.join("seen-second-contract"),"").unwrap();
                }
            }
            if path == "/openapi.json" {fs::write(root.join("seen-contract"),"").unwrap();}
            if req.method()!="GET" {
                let mut file=fs::OpenOptions::new().create(true).append(true).open(root.join("writes")).unwrap();
                writeln!(file,"{} {path}",req.method()).unwrap();
                if path.ends_with("/interrupt") {
                    if root.join("swap-on-stop").exists() { fs::write(root.join("alias-swap"),"").unwrap(); }
                    if root.join("switch-after").exists() { fs::write(root.join("busy"),"200").unwrap(); }
                    fs::write(root.join("idle"),"").unwrap();
                    if root.join("lost-stop").exists() {
                        return Body::from_stream(futures::stream::once(async {
                            Err::<String,_>(std::io::Error::other("lost stop response"))
                        })).into_response();
                    }
                    return Json(json!({"interrupted":!root.join("negative").exists()})).into_response();
                }
                if path.contains("/inbox/") && req.method()=="DELETE" && root.join("inbox-refused").exists() {
                    if fs::remove_file(root.join("hold-next-delete")).is_ok() {
                        fs::write(root.join("delete-in-flight"),"").unwrap();
                        until(||root.join("finish-delete").exists()).await;
                    }
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                if path.ends_with("/inbox/msg_e2") && req.method()=="DELETE" {
                    fs::remove_file(root.join("inbox")).unwrap();
                    if root.join("receipt-enabled").exists(){
                        assert!(root.join("watch-open").exists() && root.join("before-log").exists());
                    }
                    fs::write(root.join("deleted"),"").unwrap();
                    if root.join("reject-e2").exists(){return StatusCode::CONFLICT.into_response();}
                    if root.join("lost-e2").exists(){return Body::from_stream(futures::stream::once(async {
                        Err::<String,_>(std::io::Error::other("lost response"))
                    })).into_response();}
                    return StatusCode::NO_CONTENT.into_response();
                }
                if path.ends_with("/inbox/ibx-scope") && req.method()=="DELETE" {
                    fs::remove_file(root.join("inbox")).unwrap();
                    return StatusCode::NO_CONTENT.into_response();
                }
                if path.ends_with("/reply") || path.ends_with("/agent") {
                    let bytes=axum::body::to_bytes(req.into_body(),1024*1024).await.unwrap();
                    if root.join("first-mode").exists() && serde_json::from_slice::<Value>(&bytes).unwrap()["agent"]=="build"{
                        fs::write(root.join("switched-build"),"").unwrap();
                    }
                    fs::write(root.join("payload"),bytes).unwrap();
                    if matches!(mode.as_str(),"lost"|"cancel_other"|"cancel_same"|"cancel_legacy") {
                        return Body::from_stream(futures::stream::once(async {
                            Err::<String,_>(std::io::Error::other("lost response"))
                        })).into_response();
                    }
                    if mode=="reject" {tokio::time::sleep(std::time::Duration::from_millis(70)).await;}
                    return StatusCode::NO_CONTENT.into_response();
                }
                let raw=axum::body::to_bytes(req.into_body(),1024*1024).await.unwrap();
                let body:Value=serde_json::from_slice(&raw).unwrap();
                if body["files"].is_array(){fs::write(root.join("sent-files"),body["files"].to_string()).unwrap();}
                if root.join("queue-replace-page").exists() {fs::remove_file(root.join("mode-page")).unwrap();}
                if path.ends_with("/prompt") && root.join("queue-drop-reply").exists() {
                    fs::write(root.join("queue-inbox-id"),body["id"].as_str().unwrap()).unwrap();
                    return Body::from_stream(futures::stream::once(async {
                        Err::<String,_>(std::io::Error::other("lost prompt response"))
                    })).into_response();
                }
                let sent=if path=="/api/session/ses_queue_other/prompt"{"third-sent"}else{"sent"};
                fs::write(root.join(sent),json!({"id":body["id"],"type":"user","text":body["text"],"time":{"created":chrono::Utc::now().timestamp_millis()}}).to_string()).unwrap();
                return Json(json!({"id":body["id"]})).into_response();
            }
            let mut form=json!({"id":"frm-scope","sessionID":SID,"title":"Choice","fields":[{"key":"q","type":"string","title":"Color","required":true,"options":[{"value":"red","label":"Red"}],"custom":false}],"state":{"status":"pending"}});
            if matches!(mode.as_str(),"exact"|"missing_field") {
                form["fields"].as_array_mut().unwrap().push(json!({"key":"tags","type":"multiselect","required":true,"title":"Tags",
                    "options":[{"value":"a","label":"Alpha"},{"value":"b","label":"Beta"}],"custom":false}));
            }
            if root.join("seal-changed").exists() {
                if mode=="seal_form" {form["fields"][0]["options"][0]["value"]=json!("green");}
                if mode=="seal_cancel" {form["state"]=json!({"status":"cancelled"});}
            }
            if root.join("resolved").exists() && root.join("payload").exists() {
                form["state"]=json!({"status":"answered","answer":{"q":"blue"}});
                if matches!(mode.as_str(),"exact"|"changed"|"missing_field"|"lost") {form["state"]["answer"]["q"]=json!("red");}
                if mode=="exact" {form["state"]["answer"]["tags"]=json!(["a","b"]);}
                if mode=="changed" {form["title"]=json!("Changed");}
                if mode=="wrong_id" {form["id"]=json!("frm-other");}
                if mode=="wrong_sid" {form["sessionID"]=json!("other");}
                if mode=="extra" {form["state"]["answer"]=json!({"q":"red","extra":"injected"});}
                if mode=="missing_answer" {form["state"]=json!({"status":"answered"});}
                if mode.starts_with("cancel_") {form["state"]=json!({"status":"cancelled"});if mode=="cancel_other" {form["title"]=json!("Other");}}
                if path.ends_with("/permission") || path.ends_with("/form") {
                    return Json(json!({"data":[]})).into_response();
                }
            }
            let mut permission=json!({"id":"perm-scope","sessionID":SID,"projectID":"prj-scope","action":"read","resources":["fixture"],"save":["fixture"],"metadata":{}});
            if let Ok(style)=fs::read_to_string(root.join("empty-save")) {permission["save"]=if style=="blank"{json!([" "])}else{json!([])};}
            if mode=="partial" {permission["save"]=json!(["fixture","second"]);}
            if root.join("scope-changed").exists() {permission["save"]=json!(["*"]);}
            if mode.starts_with("global") && path.ends_with("/permission") {return StatusCode::NOT_FOUND.into_response();}
            if mode.starts_with("global") && path=="/api/permission/request" {
                let dir=if mode=="global_bad" && root.join("seal-changed").exists(){&root}else{&project};
                let rows=if root.join("payload").exists(){vec![]}else{vec![permission]};
                return Json(json!({"location":{"directory":dir},"data":rows})).into_response();
            }
            // 仅在同一连接的密封 GET 以及随后重新核对待办的 GET 都完成后，
            // 替换一次观察实时回合的会话响应，后续立即恢复原项目。
            if path=="/api/session/ses_r3_scope/permission" && fs::remove_file(root.join("sealed-session")).is_ok() && fs::read_to_string(root.join("late-change")).unwrap()!="rules" {
                fs::write(root.join("pending-reread"),"").unwrap();
            }
            if path=="/api/session/ses_r3_scope" {
                let mut info=json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{"idle":1700000000000_i64}});
                if let Ok(peer)=fs::read_to_string(root.join("sealed-peer")){
                    if peer==remote.to_string(){
                        fs::write(root.join("sealed-session"),"").unwrap();
                        if fs::read_to_string(root.join("late-change")).unwrap()=="rules" {
                            fs::write(root.join("rules-observed"),"").unwrap();
                            info["permissions"]=json!([{"action":"read"}]);
                            return Json(json!({"data":info})).into_response();
                        }
                    }else if fs::remove_file(root.join("pending-reread")).is_ok() {
                        let change=fs::read_to_string(root.join("late-change")).unwrap();
                        match change.as_str(){
                            "project"=>info["projectID"]=json!("another"),
                            "location"=>info["location"]["directory"]=json!(project.canonicalize().unwrap()),
                            "directory"=>{
                                fs::create_dir(root.join("new-project")).unwrap();
                                fs::remove_file(&project).unwrap();
                                std::os::unix::fs::symlink(root.join("new-project"),&project).unwrap();
                            }
                            _=>unreachable!(),
                        }
                        fs::write(root.join("late-observed"),"").unwrap();
                        return Json(info).into_response();
                    }
                }
                if let Ok(style)=fs::read_to_string(root.join("bad-rules")){
                    info["permissions"]=json!([{"action":"read"}]);
                    return Json(if style=="wrapped"{json!({"data":info})}else{info}).into_response();
                }
            }
            if root.join("first-mode").exists() && !root.join("sent").exists() {
                let shape=fs::read_to_string(root.join("first-mode")).unwrap();
                let selected=root.join("payload").exists();
                if path=="/api/agent" && shape!="missing" {
                    let mut agents=json!([{"id":"plan","name":"Plan","mode":"primary","hidden":false},
                        {"id":"build","name":"Build","mode":"primary","hidden":false}]);
                    match shape.as_str(){
                        "hidden"=>agents[1]["hidden"]=json!(true),
                        "subagent"=>agents[1]["mode"]=json!("subagent"),
                        "deleted"=>{agents.as_array_mut().unwrap().pop();},
                        _=>{}
                    }
                    return Json(json!({"location":{"directory":project},"data":agents})).into_response()
                }
                if path=="/api/session/ses_r3_scope" && !root.join("busy").exists(){
                    let mut value=json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{"created":100,"updated":120}});
                    value["cost"]=json!(0);
                    value["tokens"]=json!({"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}});
                    if selected {
                        if fs::remove_file(root.join("fault-armed")).is_ok(){
                            fs::write(root.join("fault-fired"),"").unwrap();
                            match shape.as_str(){
                                "post-project"=>value["projectID"]=json!("wrong"),
                                "post-directory"=>value["location"]["directory"]=json!(root),
                                "post-output"=>value["tokens"]["output"]=json!(1),
                                "post-fail"=>return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                                _=>unreachable!(),
                            }
                        }
                        value["agent"]=json!(if shape=="missing" || shape=="changed" {"build"}else{"plan"});
                        if shape=="project" {value["projectID"]=json!("wrong");}
                        if shape=="cost"{value["cost"]=json!(1);}
                        if shape=="output"{value["tokens"]["output"]=json!(1);}
                        if root.join("switched-build").exists(){value["agent"]=json!("build");}
                    }
                    return Json(value).into_response();
                }
                if selected && path=="/api/session/ses_r3_scope/message" {
                    let query=req.uri().query().unwrap_or("");
                    let n=if query.contains("cursor=last"){2}else{usize::from(query.contains("cursor=next"))};
                    let mut row=json!({"id":"msg_mode","type":"agent-switched","agent":"plan","time":{"created":110}});
                    let tail=json!({"data":[],"cursor":{"previous":null,"next":null}});
                    if n>0 {
                        if shape.starts_with("post-") && !root.join("fault-fired").exists(){fs::write(root.join("fault-armed"),"").unwrap();}
                        if shape=="aba" && n==1 {return Json(json!({"data":[
                            {"id":"msg_b","type":"agent-switched","agent":"build","previous":"plan","time":{"created":111}},
                            {"id":"msg_p","type":"agent-switched","agent":"plan","previous":"build","time":{"created":112}}
                        ],"cursor":{"previous":"prev2","next":"last"}})).into_response();}
                        if shape=="cycle"{return Json(json!({"data":[row],"cursor":{"previous":"prev","next":"next"}})).into_response();}
                        if shape=="failed"{return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                        if shape=="next"{return Json(json!({"data":[],"cursor":{"previous":null,"next":"more"}})).into_response();}
                        return Json(tail).into_response();
                    }
                    if shape.starts_with("during-") {
                        fs::write(root.join("busy"),"150").unwrap();
                        if shape=="during-page" {
                            return Json(json!({"data":[row,{"type":"user","id":"msg_late","text":"desktop"}],"cursor":{"previous":"p","next":"next"}})).into_response();
                        }
                    }
                    if shape=="missing"{row["agent"]=json!("build");}
                    let mut page=json!({"data":[row],"cursor":{"previous":"prev","next":"next"}});
                    if shape=="overlap"{page["data"].as_array_mut().unwrap().insert(0,json!({"id":"msg_mode","type":"user","text":"hidden"}));}
                    if shape=="truncated"{page["cursor"]["next"]=Value::Null;}
                    if shape=="blank"{page["cursor"]["next"]=json!("");}
                    if shape=="scalar"{page["cursor"]=json!("next");}
                    return Json(page).into_response();
                }
            }
            Json(match path.as_str(){
                "/api/agent" if root.join("foreign").exists()=>json!({"location":{"directory":root},"data":[{"id":"plan","name":"Plan","mode":"primary","hidden":false}]}),
                "/api/agent" if root.join("hidden-missing").exists()=>json!({"location":{"directory":project},"data":[{"id":"plan","name":"Plan","mode":"primary"}]}),
                "/api/agent"=>json!({"location":{"directory":project},"data":[{"id":"plan","name":"plan","mode":"primary","hidden":false}]}),
                "/api/session/ses_r3_scope/inbox" if root.join("queue-inbox-id").exists()=>
                    json!({"data":[{"id":fs::read_to_string(root.join("queue-inbox-id")).unwrap(),"type":"user","payload":{"text":"fixture"},"delivery":"queue"}]}),
                "/api/session/ses_r3_scope/inbox" if root.join("inbox").exists()=>{
                    let bytes=fs::read(root.join("inbox")).unwrap();
                    if bytes.is_empty(){json!({"data":[{"id":"ibx-scope","type":"user","text":"fixture","delivery":"queue"}]})}
                    else {json!({"data":serde_json::from_slice::<Value>(&bytes).unwrap()})}
                },
                "/api/session/ses_r3_scope/form" if root.join("pending").exists()=>json!({"data":[form]}),
                "/api/session/ses_r3_scope/form/frm-scope"=>json!({"data":form}),
                "/api/session/ses_r3_scope/permission" if root.join("pending").exists()=>json!({"data":[permission]}),
                "/api/session/ses_r3_scope/permission/perm-scope"=>json!({"data":permission}),
                "/api/info"=>{clients.lock().unwrap().insert(remote); json!({"version":"2.6.6","pid":pid,"urls":[endpoint]})},
                "/openapi.json"=>{
                    let sealed=clients.lock().unwrap().remove(&remote);
                    if sealed && root.join("sealed-inbox-case").exists() {
                        assert!(sealed_inbox_peers.lock().unwrap().insert(remote));
                    }
                    if sealed && root.join("late-change").exists() {fs::write(root.join("sealed-peer"),remote.to_string()).unwrap();}
                    if sealed && root.join("hold").exists(){
                        fs::write(root.join("entered"),"").unwrap();
                        until(|| !root.join("hold").exists()).await;
                    }
                    let mut doc: Value = serde_json::from_str(include_str!("../../per-op-full.json")).unwrap();
                    if let Ok(bytes)=fs::read(root.join("contract")) {
                        doc=serde_json::from_slice(&bytes).unwrap();
                    }
                    if root.join("no-send").exists() {
                        doc["paths"].as_object_mut().unwrap().remove("/api/session/{sessionID}/prompt");
                    }
                    doc
                }
                "/api/session/ses_queue_other" if root.join("third-session").exists()=>json!({"id":"ses_queue_other","projectID":"prj-scope","location":{"directory":project},"time":{"idle":100}}),
                "/api/session/ses_queue_other/message" if root.join("third-session").exists()=>{
                    let data=fs::read(root.join("third-sent")).ok().map(|b|serde_json::from_slice::<Value>(&b).unwrap()).into_iter().collect::<Vec<_>>();
                    json!({"data":data,"cursor":{"previous":null,"next":null}})
                }
                "/api/session/ses_r3_scope" if root.join("different-project").exists()=>json!({"id":SID,"projectID":"another","location":{"directory":project},"time":{"idle":1700000000000_i64}}),
                "/api/session/ses_r3_scope" if root.join("unknown-activity").exists()=>json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{}}),
                "/api/session/ses_r3_scope" if root.join("idle").exists() && root.join("bad-time").exists()=>json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":serde_json::from_slice::<Value>(&fs::read(root.join("bad-time")).unwrap()).unwrap()}),
                "/api/session/ses_r3_scope" if root.join("busy").exists()=>{
                    let busy=fs::read_to_string(root.join("busy")).unwrap().parse::<i64>().unwrap();
                    let idle=if root.join("idle").exists(){busy}else{0};
                    json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{"busy":busy,"idle":idle}})
                }
                "/api/session/ses_r3_scope" if (root.join("healthy").exists() || root.join("confirm-mode").exists()) && root.join("payload").exists()=>json!({"id":SID,"projectID":"prj-scope","agent":"plan","location":{"directory":project},"time":{"idle":1700000000000_i64}}),
                "/api/session/ses_r3_scope" if root.join("healthy").exists()=>json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{"created":1700000000000_i64}}),
                "/api/session/ses_r3_scope" if root.join("null-agent").exists()=>json!({"id":SID,"projectID":"prj-scope","agent":null,"location":{"directory":project},"time":{"idle":1700000000000_i64}}),
                "/api/session/ses_r3_scope"=>json!({"id":SID,"projectID":"prj-scope","location":{"directory":project},"time":{"idle":1700000000000_i64}}),
                "/api/session/ses_r3_scope/message" if root.join("mode-page").exists()=>
                    serde_json::from_slice::<Value>(&fs::read(root.join("mode-page")).unwrap()).unwrap(),
                "/api/session/ses_r3_scope/message"=>{
                    let mut data=fs::read(root.join("sent")).ok().map(|b|serde_json::from_slice::<Value>(&b).unwrap()).into_iter().collect::<Vec<_>>();
                    if let Ok(page)=fs::read(root.join("queue-end")) {
                        data.extend(serde_json::from_slice::<Vec<Value>>(&page).unwrap().into_iter().rev());
                    }
                    json!({"data":data,"cursor":{"previous":null,"next":null}})
                }
                _=>json!({"data":[],"location":{"directory":project}}),
            }).into_response()
        }
    });
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .unwrap();
}

pub(crate) async fn replacement_service(root: PathBuf, version: &'static str) {
    assert_eq!(std::env::current_exe().unwrap(), root.join("opencode"));
    assert_eq!(std::env::current_dir().unwrap(), root);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let pid = std::process::id();
    fs::write(
        root.join("replacement.json"),
        json!({"pid":pid,"id":"r3-new-service","version":"2.6.6",
        "url":endpoint,"password":"fixture","startedAt":process_start_ms_sysinfo(pid).unwrap()})
        .to_string(),
    )
    .unwrap();
    fs::rename(root.join("replacement.json"), root.join("service.json")).unwrap();
    fs::write(
        root.join("new-port"),
        listener.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        let root = root.clone();
        let url = endpoint.clone();
        async move {
            if req.uri().path() == "/api/info" {
                fs::write(root.join("replacement-info"), "").unwrap();
            } else {
                fs::write(root.join("replacement-content"), "").unwrap();
            }
            Json(json!({"version":version,"pid":pid,"urls":[url]}))
        }
    });
    axum::serve(listener, app).await.unwrap();
}
