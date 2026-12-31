//! 合成 OpenCode 服务和两扇 PTY。通过真实 libproc、Unix 桥、密封 TCP 及动作账本，
//! 只用本测试程序的副本提供模拟协议，不使用安装目录或测试准入白名单。
use super::*;
use crate::services::opencode_native::codes;
use axum::{extract::ConnectInfo, Json};
use std::fs;
use std::sync::atomic::Ordering;

const SID: &str = "ses_r3_scope";
const CREATED_SID: &str = "ses_tuvis_0123456789abcdef0123456789abcdef";
const ROOT_ENV: &str = "TUVIS_R3_SCOPE_FIXTURE_ROOT";

async fn until(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(12), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("fixture did not reach checkpoint");
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn service(root: PathBuf) {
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
                    let mut doc: Value = serde_json::from_str(include_str!("../../../tests/fixtures/opencode-native/per-op-full.json")).unwrap();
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

struct Window {
    owner: OwnedChild,
    pid: u32,
    path: PathBuf,
    sid: Arc<StdMutex<String>>,
    observer: tokio::task::JoinHandle<()>,
}

impl Window {
    async fn new(home: &Path, port: u16, session: &str) -> Self {
        let mut owner = OwnedChild(
            Command::new("python3")
                .args([
                    "-I",
                    "-u",
                    "-c",
                    r#"
import os, pty, sys, socket, signal
r,w = os.pipe()
ctrl,send = os.pipe()
pid,master=pty.fork()
if pid==0:
    signal.alarm(90)
    signal.signal(signal.SIGHUP, lambda *_: os._exit(0))
    s=socket.create_connection(('127.0.0.1',int(sys.argv[1])))
    os.write(w,b'1')
    os.close(send)
    for port in os.fdopen(ctrl):
        if s: s.close()
        s=socket.create_connection(('127.0.0.1',int(port))) if int(port) else None
        with open(os.path.join(sys.argv[2],str(os.getpid())+".moved"),"w") as f:
            f.write(port.strip())
    os._exit(0)
os.close(w)
assert os.read(r,1)==b'1'
print(pid)
os.close(ctrl)
for port in sys.stdin:
    os.write(send,port.encode())
os.close(master)
os.waitpid(pid,0)
"#,
                    &port.to_string(),
                    home.to_str().unwrap(),
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let pid: u32 = StdBufReader::new(owner.0.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap()
            .parse()
            .unwrap();
        let boot = format!("scope-{pid}");
        let sid = Arc::new(StdMutex::new(session.to_owned()));
        let current = sid.clone();
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dir = opencode_observation::registration_dir_for(home);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{pid}.json"));
        fs::write(
            &path,
            json!({"pid":pid,"boot":boot,"port":server.local_addr().unwrap().port()}).to_string(),
        )
        .unwrap();
        let observer = tokio::spawn(async move {
            let app=axum::Router::new().fallback(move ||{
                let value=json!({"pid":pid,"boot":boot,"route":{"type":"session","sessionID":current.lock().unwrap().clone()}});
                async move {Json(value)}
            });
            axum::serve(server, app).await.unwrap();
        });
        Self {
            owner,
            pid,
            path,
            sid,
            observer,
        }
    }
    async fn reconnect(&mut self, root: &Path, port: u16) {
        writeln!(self.owner.0.stdin.as_mut().unwrap(), "{port}").unwrap();
        let file = root.join(format!("{}.moved", self.pid));
        until(|| fs::read_to_string(&file).ok().as_deref() == Some(port.to_string().as_str()))
            .await;
    }
    // 读取线程停在同步内核事实屏障，切回不依赖该线程驱动的 Tokio 定时器。
    fn restore_after_conflict(&mut self, root: &Path, first: u16) {
        let wait = |done: &dyn Fn() -> bool| {
            let start = std::time::Instant::now();
            while !done() {
                assert!(start.elapsed() < Duration::from_secs(8));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(&|| root.join("peer-conflict").exists());
        writeln!(self.owner.0.stdin.as_mut().unwrap(), "{first}").unwrap();
        let file = root.join(format!("{}.moved", self.pid));
        wait(&|| fs::read_to_string(&file).ok().as_deref() == Some(first.to_string().as_str()));
        fs::remove_file(root.join("hold-peer-conflict")).unwrap();
    }
    fn close(&mut self) {
        drop(self.owner.0.stdin.take());
        self.owner.0.wait().unwrap();
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        self.observer.abort();
        opencode_observation::remove_observation_for_pid_for_tests(self.pid);
    }
}

struct Rig {
    app: axum::Router,
    hub: Arc<NativeHub>,
    root: PathBuf,
    _temp: tempfile::TempDir,
    _svc: OwnedChild,
    a: Window,
    b: Window,
    id: String,
    listener: u64,
    hold: Arc<super::super::projection::ClaimPostCommitHold>,
}
impl Drop for Rig {
    fn drop(&mut self) {
        self.hold.release.store(true, Ordering::SeqCst);
        self.hub.stop_outbox_for_listener(self.listener);
        self.hub.revoke_http_bound_token(self.listener);
    }
}
impl Rig {
    async fn setup(late: bool) -> Self {
        Self::setup_location(late, false).await
    }
    async fn setup_location(late: bool, alias: bool) -> Self {
        Self::setup_primary(late, alias, SID).await
    }
    async fn setup_primary(late: bool, alias: bool, primary: &str) -> Self {
        let temp = tempfile::Builder::new()
            .prefix("r3-w-")
            .tempdir_in(if primary == CREATED_SID {
                env!("CARGO_MANIFEST_DIR")
            } else {
                "/tmp"
            })
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        if primary == CREATED_SID {
            fs::write(
                root.join("created-session"),
                primary.strip_prefix("ses_tuvis_").unwrap(),
            )
            .unwrap();
        }
        if alias {
            fs::create_dir(root.join("real-project")).unwrap();
            std::os::unix::fs::symlink(root.join("real-project"), root.join("project")).unwrap();
        } else {
            fs::create_dir(root.join("project")).unwrap();
        }
        let input = DiscoveryInput {
            state_file: root.join("service.json"),
            home: root.clone(),
        };
        let store = DeviceStore::memory();
        store.with(|c|{
            persist_device(c,&NewDevice{id:DEV_ID.into(),name:"scope".into(),ua:"test".into(),origin_ip:"127.0.0.1".into(),via:"lan".into(),paired_at:chrono::Utc::now().timestamp_millis()}).unwrap();
            c.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('remote.opencode_native_enabled','true')",[]).unwrap();
        });
        let mut built = NativeHub::with_sources(
            store.clone(),
            input.clone(),
            Arc::new(process_start_ms_sysinfo),
            Some(Arc::new(|_| false)),
            None,
        );
        let hold = built.arm_claim_post_commit_hold_for_tests();
        if !late {
            hold.release.store(true, Ordering::SeqCst);
        }
        let hub = Arc::new(built);
        let paths = BridgePaths::in_dir(root.join("bridge"));
        hub.start_bridge_with(paths, input.clone(), Arc::new(process_start_ms_sysinfo))
            .await
            .unwrap();
        let exe = root.join("opencode");
        let copied_bytes = fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        if std::env::var_os("TUVIS_TEST_SCOPE_CLOCK").is_some() {
            eprintln!("MAC_SCOPE fixture_binary_bytes={copied_bytes}");
        }
        let svc = OwnedChild(
            Command::new(&exe)
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(ROOT_ENV, &root)
                .current_dir(&root)
                .spawn()
                .unwrap(),
        );
        until(|| input.state_file.exists() && hub.bridge_runtime().is_some()).await;
        until(|| std::fs::metadata(&input.state_file).is_ok_and(|m| m.len() > 0)).await;
        let desc: Value = serde_json::from_slice(&fs::read(&input.state_file).unwrap()).unwrap();
        let port = reqwest::Url::parse(desc["url"].as_str().unwrap())
            .unwrap()
            .port()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(4), async {
            while !hub.bridge_status().await.unwrap().attested {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap();
        let a = Window::new(&root, port, primary).await;
        let b = Window::new(&root, port, "ses_other").await;
        opencode_observation::collect_once_in_for_tests(&root).await;
        let windows = hub.windows_opened_sessions_checked(primary).unwrap();
        assert_eq!(windows.len(), 1);
        let id = windows[0].identity.clone();
        assert_eq!(windows[0].pid, a.pid);
        let mut state = crate::remote::server::test_remote_state_with_native_hub(hub.clone());
        state.store = store;
        if primary == CREATED_SID {
            let marker = root.join("unexpected-launch");
            state.resume_spawner = Arc::new(move |_| {
                fs::write(&marker, "").unwrap();
                Err("unexpected launch".into())
            });
        }
        let session = make_session(primary, &root.join("project"), a.pid);
        state.fresh_session_snapshot = Box::new(move |_| crate::adapter::scan_bus::FreshSnapshot {
            data: crate::session::SessionsResponse {
                sessions: vec![session.clone()],
                total_count: 1,
                waiting_count: 0,
            },
            window_creations: Default::default(),
            version: 1,
            epoch: 1,
            degraded: false,
            scanned_at: std::time::Instant::now(),
            relay_observations: Vec::new(),
        });
        state.injector = Arc::new(NoopInjector);
        state.host_source = Box::new(|| json!({"host":{"hostId":HOST_ID}}));
        let app = router(Arc::new(state));
        let listener = hub.reserve_http_bound_token();
        assert!(hub.publish_http_listener_once(listener));
        let app = if primary == CREATED_SID {
            app.layer(axum::Extension(
                crate::remote::server::OpenCodeLifecycleListener(listener),
            ))
        } else {
            app
        };
        hub.start_outbox_for_listener(Arc::new(Vec::new), listener);
        until(|| hub.windows_bound_ready_for_tests()).await;
        Self {
            app,
            hub,
            root,
            _temp: temp,
            _svc: svc,
            a,
            b,
            id,
            listener,
            hold,
        }
    }
    async fn view(&self) -> Value {
        let sid = if self.root.join("created-session").exists() {
            CREATED_SID
        } else {
            SID
        };
        let (status, view) = get_json(
            &self.app,
            &format!(
                "/m/api/v1/opencode/view?session_id={sid}&windowIdentity={}",
                self.id
            ),
        )
        .await;
        assert_eq!(status, 200, "{view}");
        assert_eq!(view["attributionTrack"], "physical_v2", "{view}");
        view
    }
    async fn overlap(&self) {
        *self.b.sid.lock().unwrap() = SID.into();
        opencode_observation::collect_once_in_for_tests(&self.root).await;
        let rows = self.hub.windows_opened_sessions_checked(SID).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|w| w.pid == self.a.pid));
        assert!(rows.iter().any(|w| w.pid == self.b.pid));
    }
    fn writes(&self) -> usize {
        fs::read_to_string(self.root.join("writes"))
            .unwrap_or_default()
            .lines()
            .count()
    }
    fn send(&self, view: &Value, action: &str) -> tokio::task::JoinHandle<(StatusCode, Value)> {
        let body = send_payload(
            action,
            SID,
            view["bindingToken"].as_str().unwrap(),
            "local fixture",
            "queue",
            vec![],
        );
        let cap = view["capabilityRevision"].as_str().unwrap().to_string();
        let app = self.app.clone();
        let id = self.id.clone();
        tokio::spawn(
            async move { post_action(&app, Some(&id), body, Some(&cap), None, None).await },
        )
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_window_write_scope_physical() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(false).await;
    let view = rig.view().await;
    assert_eq!(
        view["operationDecisions"]["send"]["allowed"], true,
        "{view}"
    );
    fs::write(rig.root.join("hold"), "").unwrap();
    let posted = rig.send(&view, "act_scope_prepare");
    until(|| rig.root.join("entered").exists() || posted.is_finished()).await;
    if !rig.root.join("entered").exists() {
        panic!("未到达同连接契约请求 {:?}", posted.await);
    }
    rig.overlap().await;
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (_, body) = posted.await.unwrap();
    assert_eq!(rig.writes(), 0);
    assert_eq!(body["state"], "queued", "{body}");
    rig.b.close();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let next = rig.hub.windows_outbox_worker_scopes().unwrap();
    assert_eq!(
        body["reasonCode"],
        "OC_WINDOW_SCOPE_SHARED",
        "{body}, worker_would_dispatch={}",
        !next.is_empty()
    );
    assert!(next.is_empty());
    let row=rig.hub.store().with(|conn|conn.query_row("SELECT a.reason_code, o.command_json FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id) WHERE a.action_id='act_scope_prepare'",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).unwrap());
    assert_eq!(row.0, "OC_WINDOW_SCOPE_SHARED");
    assert!(row.1.contains("local fixture"));
    let (status, outbox) = get_json_with_binding(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/outbox?session_id={SID}&windowIdentity={}",
            rig.id
        ),
        view["bindingToken"].as_str().unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{outbox}");
    assert_eq!(outbox["items"][0]["text"], "local fixture", "{outbox}");
    let (status, retract) = post_action(
        &rig.app,
        Some(&rig.id),
        json!({
            "sessionId":SID,"actionId":"act_scope_retract","bindingToken":view["bindingToken"],
            "operation":{"kind":"retract_outbox","targetActionId":"act_scope_prepare"}
        }),
        view["capabilityRevision"].as_str(),
        None,
        outbox["items"][0]["rowRevision"].as_str(),
    )
    .await;
    assert_eq!(status, 200, "{retract}");
    assert_eq!(retract["state"], "settled", "{retract}");
    assert_eq!(retract["reasonCode"], "local_outbox_applied", "{retract}");
    assert_eq!(
        stage_state(&rig.view().await, "S8"),
        ("ok".into(), Some("local_outbox_applied".into()))
    );
    let original = rig.hub.store().with(|conn| {
        conn.query_row(
            "SELECT a.state,a.reason_code,o.command_json FROM opencode_native_actions a
             JOIN opencode_outbox o USING(action_id) WHERE a.action_id='act_scope_prepare'",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .unwrap()
    });
    assert_eq!(
        original,
        ("not_sent".into(), "outbox_retracted".into(), None)
    );
    assert_eq!(rig.writes(), 0);
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_window_write_scope_physical_after_claim() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(true).await;
    let view = rig.view().await;
    let posted = rig.send(&view, "act_scope_after_claim");
    let started = tokio::time::timeout(Duration::from_secs(12), rig.hold.started.notified()).await;
    if started.is_err() {
        rig.hold.release.store(true, Ordering::SeqCst);
        panic!("未到达认领后闸 {:?}", posted.await);
    }
    rig.overlap().await;
    rig.hold.release.store(true, Ordering::SeqCst);
    let (_, body) = posted.await.unwrap();
    assert_eq!(body["state"], "unconfirmed", "{body}");
    assert_eq!(
        rig.hub.store().with(|conn| conn
            .query_row(
                "SELECT state FROM opencode_native_actions WHERE action_id='act_scope_after_claim'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap()),
        "unconfirmed"
    );
    assert_eq!(rig.writes(), 0);
    rig.b.close();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    assert!(rig.hub.windows_outbox_worker_scopes().unwrap().is_empty());
    assert_eq!(rig.writes(), 0);
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_window_write_scope_physical_unresolved_sibling() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(false).await;
    let view = rig.view().await;
    assert_eq!(
        view["operationDecisions"]["send"]["allowed"], true,
        "{view}"
    );
    rig.overlap().await;
    assert_eq!(rig.view().await["admissionEvidence"]["sharedSession"], true);
    opencode_observation::expire_window_fixture(rig.b.pid);
    let stale = rig.view().await;
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let registration = fs::read(&rig.b.path).unwrap();
    fs::remove_file(&rig.b.path).unwrap();
    let disconnected = rig.view().await;
    opencode_observation::expire_window_fixture(rig.b.pid);
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let expired = rig.view().await;
    assert_eq!(
        rig.hub.windows_opened_sessions_checked(SID).unwrap().len(),
        1
    );
    // 展示已经过期，只剩 B 的拒写证据。R1 的 /current 在途时同进程换到 R2。
    let pid = rig.b.pid;
    let path = rig.b.path.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let r1 = json!({"pid":pid,"boot":"replacement-one","port":port});
    let r2 = json!({"pid":pid,"boot":"replacement-two","port":port});
    fs::write(&path, r1.to_string()).unwrap();
    let current_path = path.clone();
    let next = r2.clone();
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        if req.uri().path() == "/current" {
            fs::write(&current_path, next.to_string()).unwrap();
        }
        let result = json!({"pid":pid,"boot":"replacement-one","route":{"type":"home"}});
        async move { Json(result) }
    });
    let replacement = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    replacement.abort();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        r2.to_string(),
        "必须命中 /current 换代"
    );
    assert!(opencode_observation::observation_for_pid_for_tests(pid).is_none());
    let after_reload = rig.view().await;
    assert_eq!(
        after_reload["routeReasonCode"], "OC_WINDOW_SCOPE_SHARED",
        "R1 迟到的首页响应不能证明 B 已离开"
    );
    let (_, body) = rig.send(&expired, "act_scope_lost").await.unwrap();
    assert_eq!(rig.writes(), 0, "失联不能代签退窗：{body}");
    for v in [&stale, &disconnected, &expired, &after_reload] {
        assert_eq!(v["routeReasonCode"], "OC_WINDOW_SCOPE_SHARED");
        assert_eq!(v["operationDecisions"]["send"]["allowed"], false);
        assert_eq!(v["capabilities"]["read_messages"]["allowed"], true);
    }
    assert_eq!(body["reasonCode"], "OC_WINDOW_SCOPE_SHARED");
    fs::write(&rig.b.path, registration).unwrap();
    *rig.b.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    assert_eq!(
        rig.view().await["operationDecisions"]["send"]["allowed"],
        true
    );
    rig.overlap().await;
    fs::remove_file(&rig.b.path).unwrap();
    assert_eq!(
        rig.view().await["routeReasonCode"],
        "OC_WINDOW_SCOPE_SHARED"
    );
    rig.b.close();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let restored = rig.view().await;
    assert_eq!(restored["operationDecisions"]["send"]["allowed"], true);
    let (status, reply) = rig.send(&restored, "act_scope_new").await.unwrap();
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["state"], "confirmed", "{reply}");
    assert_eq!(rig.writes(), 1);
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_window_write_scope_physical_upload() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let view = rig.view().await;
    let path = rig.a.path.clone();
    let publishes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = publishes.clone();
    let _probe = crate::remote::attachments::publish_probe::watch(
        &rig.root.join("project"),
        Arc::new(move |published| {
            if published {
                count.fetch_add(1, Ordering::SeqCst);
            } else {
                fs::remove_file(&path).unwrap();
            }
        }),
    );
    let (status, reply) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "scope.txt",
        b"fixture",
        view["bindingToken"].as_str().unwrap(),
        view["capabilityRevision"].as_str().unwrap(),
    )
    .await;
    assert!(
        !rig.a.path.exists(),
        "must reach before_publish: {status} {reply}"
    );
    assert_eq!(publishes.load(Ordering::SeqCst), 0);
    assert_eq!(status, 409, "{reply}");
    assert_eq!(
        rig.hub.store().with(|c| c
            .query_row("SELECT count(*) FROM opencode_upload_objects", [], |r| r
                .get::<_, i64>(0))
            .unwrap()),
        0
    );
    assert!(!rig
        .root
        .join("project/.tuvis-attachments/ses_r3_scope/scope.txt")
        .exists());
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_window_write_scope_physical_only_original_lost_is_stale() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let locked = opencode_observation::fresh_opened_window_for_pid(SID, rig.a.pid).unwrap();
    let mut hub = NativeHub::with_sources(
        rig.hub.store().clone(),
        DiscoveryInput {
            home: rig.root.clone(),
            state_file: rig.root.join("service.json"),
        },
        Arc::new(process_start_ms_sysinfo),
        Some(Arc::new(|_| false)),
        None,
    );
    hub.arm_binding_gate_for_tests(
        Arc::new(opencode_observation::fresh_opened_window),
        Arc::new(opencode_observation::production_process_fact),
        Arc::new(super::super::macos_process::process_executable_sha256),
        Arc::new(super::super::macos_process::process_executable_sha256),
        10000,
        250,
        rig.root.clone(),
    );
    hub.set_binary_creation_for_tests(Arc::new(super::super::platform_target::process_creation));
    let target = super::super::NativeTarget {
        runtime: super::super::RuntimeKey {
            service_id: "r3-physical-service".into(),
            pid: rig._svc.0.id(),
            started_at_ms: process_start_ms_sysinfo(rig._svc.0.id()).unwrap(),
        },
        session_id: SID.into(),
        directory: rig.root.join("project"),
    };
    hub.verify_legacy_window_scope(&target, &locked).unwrap();
    fs::remove_file(&rig.a.path).unwrap();
    let lost = hub
        .verify_legacy_window_scope(&target, &locked)
        .unwrap_err();
    assert_eq!(lost.code, "OC_BINDING_STALE", "仅原窗失联，不是旁窗冲突");
    opencode_observation::expire_window_fixture(rig.a.pid);
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    assert_eq!(
        hub.verify_legacy_window_scope(&target, &locked)
            .unwrap_err()
            .code,
        "OC_BINDING_STALE"
    );
    rig.hub.stop_bridge().await;
}

// 同一原窗在快照发布后改连另一个真实 TCP 进程。替身只提供发现信息，
// 任意读取新会话的请求均单独留痕；不预置新绑定或新桥。
async fn replacement_service(root: PathBuf, version: &'static str) {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_service_generation_changed() {
    changed_service_view("2.6.6").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_service_generation_keeps_version_error() {
    changed_service_view("different").await;
}

async fn changed_service_view(version: &'static str) {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        let root = PathBuf::from(root);
        if root.join("replace-service").exists() {
            replacement_service(root, version).await;
        } else {
            service(root).await;
        }
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(false).await;
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap();
    assert_eq!(rig.hub.verified_members_for_tests(token), Some(1));
    fs::write(rig.root.join("replace-service"), "").unwrap();
    let _next = OwnedChild(
        Command::new(rig.root.join("opencode"))
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(ROOT_ENV, &rig.root)
            .current_dir(&rig.root)
            .spawn()
            .unwrap(),
    );
    until(|| fs::metadata(rig.root.join("new-port")).is_ok_and(|m| m.len() > 0)).await;
    let port = fs::read_to_string(rig.root.join("new-port"))
        .unwrap()
        .parse()
        .unwrap();
    rig.a.reconnect(&rig.root, port).await;
    let (status, body) = get_json(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
            rig.id
        ),
    )
    .await;
    assert_eq!(status, 409);
    assert!(rig.root.join("replacement-info").exists());
    assert!(!rig.root.join("replacement-content").exists());
    assert_eq!(rig.hub.verified_members_for_tests(token), None);
    assert!(body.get("messages").is_none() && body.get("bindingToken").is_none());
    assert_eq!(rig.writes(), 0);
    let stages = &body["connectivityStages"];
    if version != "2.6.6" {
        assert_eq!(body["reasonCode"], "OC_VERSION_MISMATCH");
        assert_eq!(stages[3]["reasonCode"], "info_mismatch");
        assert_eq!(stages[2]["status"], "skipped");
        return;
    }
    assert_eq!(body["reasonCode"], "OC_RUNTIME_UNVERIFIED");
    assert_eq!(stages[2]["reasonCode"], "generation_drifted");
    assert_eq!(stages[2]["status"], "fail");
    assert_eq!(stages[0]["status"], "ok");
    assert_eq!(stages[1]["status"], "ok");
    assert_eq!(body["reason"], "tcp_peer_rejected:generation_drifted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_board_snapshot_summary_view_401_retires_warm_display() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else {
        return;
    };
    fs::write(
        rig.root.join("mode-page"),
        json!({"data":[{"id":"msg_before","type":"user","text":"before","sessionID":SID}]})
            .to_string(),
    )
    .unwrap();
    rig.view().await;
    let board = |version| {
        let snapshot = rig.hub.board_snapshot_for_tests(version);
        let row = snapshot
            .data
            .sessions
            .iter()
            .find(|row| row.pid == rig.a.pid && row.id == SID)
            .unwrap();
        let window = snapshot.opencode_windows.for_session(row).unwrap();
        assert_eq!(window.identity, rig.id);
        (row.last_message.clone(), window.summary_state)
    };
    use crate::adapter::opencode::OpenCodeSummaryState;
    assert_eq!(
        board(1),
        (Some("before".into()), OpenCodeSummaryState::Text)
    );
    fs::write(rig.root.join("deny-view-messages"), "").unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let error = rig
        .hub
        .windows_readonly_view_with_evidence(&session, None, Some(&rig.id), Some(DEV_ID))
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, codes::OC_UNAUTHORIZED);
    assert!(rig.root.join("view-denied").exists());
    assert_eq!(rig.writes(), 0);
    assert_eq!(board(2), (None, OpenCodeSummaryState::Unknown));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_service_generation_original_window_gone() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let _original = rig.view().await;
    rig.a.close();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let error = rig
        .hub
        .windows_readonly_view_with_evidence(&session, None, Some(&rig.id), Some(DEV_ID))
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, "OC_RUNTIME_UNVERIFIED");
    let stages = crate::services::opencode_native::connectivity::build_stages_for_error(
        &error.code,
        Some(&error.message),
        None,
    );
    assert_eq!(stages[0].reason_code, Some("window_generation_mismatch"));
    assert_eq!(stages[2].status, "skipped");
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_fix1_consumer_stops_while_view_waits_for_confirmation() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let app = rig.app.clone();
    let uri = format!(
        "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
        rig.id
    );
    fs::write(rig.root.join("hold-confirm"), "").unwrap();
    let request = tokio::spawn(async move { get_json(&app, &uri).await });
    until(|| rig.root.join("confirm-entered").exists()).await;
    rig.hub.stop_outbox_for_listener(rig.listener);
    assert!(!rig.hub.windows_bound_ready_for_tests());
    fs::remove_file(rig.root.join("hold-confirm")).unwrap();
    let (status, view) = request.await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(view["admissionEvidence"]["generationReady"], false);
    assert_ne!(view["operationDecisions"]["send"]["allowed"], true);
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_fix1_ambiguous_view_returns_selection_stage() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    rig.overlap().await;
    let (status, body) = get_json(
        &rig.app,
        &format!("/m/api/v1/opencode/view?session_id={SID}"),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["reasonCode"], "OC_WINDOW_SELECTION_REQUIRED");
    assert_eq!(
        body["connectivityStages"][0]["reasonCode"],
        "window_selection_required"
    );
    assert_eq!(body["connectivityStages"][3]["status"], "skipped");
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_fix1_second_contract_fetch_failure_keeps_read_only_view() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    fs::write(rig.root.join("fail-contract"), "").unwrap();
    let (status, view) = get_json(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
            rig.id
        ),
    )
    .await;
    assert_eq!(status, 200, "{view}");
    assert!(view["messages"].is_array());
    assert_eq!(view["connectivityStages"][1]["status"], "skipped");
    assert_eq!(
        view["connectivityStages"][5]["reasonCode"],
        "contract_fetch_failed"
    );
    assert_ne!(view["operationDecisions"]["send"]["allowed"], true);
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_fix1_send_info_listener_replaced_while_confirming() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(false).await;
    let app = rig.app.clone();
    let uri = format!(
        "/m/api/v1/session-send-info?session_id={SID}&windowIdentity={}",
        rig.id
    );
    fs::write(rig.root.join("hold-confirm"), "").unwrap();
    let request = tokio::spawn(async move { get_json(&app, &uri).await });
    until(|| rig.root.join("confirm-entered").exists() || request.is_finished()).await;
    assert!(rig.root.join("confirm-entered").exists());
    rig.hub.stop_outbox_for_listener(rig.listener);
    rig.hub.revoke_http_bound_token(rig.listener);
    rig.hub
        .wait_outbox_listener_stopped(rig.listener, Duration::from_secs(2))
        .await
        .unwrap();
    rig.listener = rig.hub.reserve_http_bound_token();
    assert!(rig.hub.publish_http_listener_once(rig.listener));
    rig.hub
        .start_outbox_for_listener(Arc::new(Vec::new), rig.listener);
    until(|| rig.hub.windows_bound_ready_for_tests()).await;
    fs::remove_file(rig.root.join("hold-confirm")).unwrap();
    let (status, body) = request.await.unwrap();
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["openCodeRouting"]["platform"], "macos");
    assert_eq!(body["injectable"], false, "{body}");
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_fix1_bridge_reload_during_confirmation_does_not_reuse_pin() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let old = rig.hub.bridge_runtime().unwrap();
    let app = rig.app.clone();
    let uri = format!(
        "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
        rig.id
    );
    fs::write(rig.root.join("hold-confirm"), "").unwrap();
    let request = tokio::spawn(async move { get_json(&app, &uri).await });
    until(|| rig.root.join("confirm-entered").exists()).await;
    let (owner, epoch) = rig.hub.begin_bridge_command(true).unwrap();
    assert_eq!(owner, rig.listener);
    rig.hub.stop_bridge_at(epoch).await;
    rig.hub
        .start_bridge_with_token(
            BridgePaths::in_dir(rig.root.join("bridge")),
            DiscoveryInput {
                state_file: rig.root.join("service.json"),
                home: rig.root.clone(),
            },
            Arc::new(process_start_ms_sysinfo),
            owner,
            epoch,
        )
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(&old, &rig.hub.bridge_runtime().unwrap()));
    fs::remove_file(rig.root.join("hold-confirm")).unwrap();
    let (status, view) = request.await.unwrap();
    assert_eq!(status, 200, "{view}");
    assert_ne!(view["admissionEvidence"]["bridge"], "confirmed");
    assert_ne!(view["operationDecisions"]["send"]["allowed"], true);
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_fix2_send_only_blocked_cache_must_not_mask_stopped_consumer() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    fs::write(rig.root.join("no-send"), "").unwrap();
    let before = rig.view().await;
    assert_eq!(before["bindingRequired"], false);
    assert_eq!(before["operationDecisions"]["send"]["allowed"], false);
    assert_eq!(
        before["operationDecisions"]["stop_session"]["allowed"],
        true
    );
    rig.hub.stop_outbox_for_listener(rig.listener);
    // 缺表会被自动补建。让测试内存库里的既有表形状失配，走与 try_lock 忙共用的 Busy 分支。
    rig.hub.store().with(|c|{
        c.execute("ALTER TABLE opencode_windows_window_routes RENAME COLUMN anchor_route_version TO unavailable_anchor",[]).unwrap();
        assert!(crate::database::migration::ensure_windows_window_routes_shape(c).is_err());
    });
    // 针对路由层读错注入。无设备的只读投影与 /view 共用裁决，避免同时触发凭据写库错误。
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let (after, evidence, status) = rig
        .hub
        .windows_readonly_view_with_evidence(
            &session,
            before["bindingToken"].as_str(),
            Some(&rig.id),
            None,
        )
        .await
        .unwrap();
    let evidence = evidence.unwrap();
    assert!(!evidence.generation_ready);
    assert_eq!(evidence.bridge, "confirmed");
    assert_ne!(
        status.reason,
        Some("OC_READ_BUSY"),
        "应命中之前相同绑定的已验证裁决"
    );
    assert!(after.binding_required);
    assert!(!after.operation_decisions["stop_session"].allowed);
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_diagnostics_fix2_bridge_stopped_during_second_contract_is_not_listening() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let app = rig.app.clone();
    let uri = format!(
        "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
        rig.id
    );
    fs::write(rig.root.join("hold-second-contract"), "").unwrap();
    let request = tokio::spawn(async move { get_json(&app, &uri).await });
    until(|| rig.root.join("second-contract-entered").exists()).await;
    rig.hub.stop_bridge().await;
    assert!(rig.hub.bridge_runtime().is_none());
    fs::remove_file(rig.root.join("hold-second-contract")).unwrap();
    let (status, after) = request.await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(
        after["connectivityStages"][4]["reasonCode"],
        "bridge_not_started"
    );
    assert_eq!(after["admissionEvidence"]["bridge"], "absent");
    assert_eq!(after["bindingRequired"], true);
    assert_eq!(rig.writes(), 0);
}

async fn contract_rig() -> Rig {
    let rig = Rig::setup(false).await;
    // 上传对象表由 DAO 按需创建。先初始化，再核对空库基线和拒绝后的同一组计数。
    rig.hub
        .store()
        .with(crate::database::migration::ensure_opencode_upload_objects_shape)
        .unwrap();
    assert_no_contract_side_effects(&rig);
    rig
}

fn assert_no_contract_side_effects(rig: &Rig) {
    assert_eq!(rig.writes(), 0);
    let counts: (i64, i64, i64) = rig
        .hub
        .store()
        .with(|conn| {
            conn.query_row(
                "SELECT (SELECT count(*) FROM opencode_native_actions),
                    (SELECT count(*) FROM opencode_outbox),
                    (SELECT count(*) FROM opencode_upload_objects)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(counts, (0, 0, 0), "动作、队列、上传对象均不得建行");
}

fn operation_contract() -> Value {
    serde_json::from_str(include_str!(
        "../../../tests/fixtures/opencode-native/per-op-full.json"
    ))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_partial_pending() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    for missing in ["form", "permission"] {
        let rig = Rig::setup(false).await;
        let mut contract = operation_contract();
        assert!(contract["paths"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("/api/session/{{sessionID}}/{missing}"))
            .is_some());
        fs::write(rig.root.join("contract"), contract.to_string()).unwrap();
        let empty = rig.view().await;
        assert_eq!(
            empty["operationDecisions"]["send"]["allowed"], false,
            "{empty}"
        );
        assert_eq!(empty["operationDecisions"]["attachments"]["allowed"], false);
        assert_eq!(
            empty["operationDecisions"]["send"]["compatibility"],
            "supported"
        );
        let (status, receipt) = rig.send(&empty, "act_r3_unknown_pending").await.unwrap();
        assert_ne!(status, StatusCode::OK, "{receipt}");
        assert_eq!(rig.writes(), 0);
        fs::write(rig.root.join("pending"), "").unwrap();
        let view = rig.view().await;
        let form = missing == "permission";
        let (unavailable, available, op, id) = if form {
            (
                "permissionsUnavailable",
                "formsUnavailable",
                "answer_group",
                "frm-scope",
            )
        } else {
            (
                "formsUnavailable",
                "permissionsUnavailable",
                "permission_once",
                "perm-scope",
            )
        };
        assert_eq!(view[unavailable], codes::OC_CONTRACT_MISSING);
        assert!(view[available].is_null(), "{view}");
        assert_eq!(view["operationDecisions"][op]["allowed"], true, "{view}");
        let item = &view["pending"][0];
        assert_eq!(item["id"], id, "{view}");
        let operation = if form {
            json!({"kind":"answer","formId":id,"contextToken":item["context_token"],"answers":{"q":{"kind":"text","value":"red"}}})
        } else {
            json!({"kind":"decide","requestId":id,"contextToken":item["context_token"],"decision":"once"})
        };
        let body = json!({"actionId":"act_r3_partial_pending","sessionId":SID,"bindingToken":view["bindingToken"],"operation":operation});
        let (status, receipt) = post_action(
            &rig.app,
            Some(&rig.id),
            body,
            view["capabilityRevision"].as_str(),
            item["objectRevision"].as_str(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(rig.writes(), 1, "{receipt}");
        assert_ne!(receipt["state"], "confirmed", "{receipt}");
        rig.hub.stop_bridge().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_contract_matrix() {
    use crate::services::opencode_native::types::NativeOperationId;
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    for (mutation, disabled) in [
        ("baseline", &[][..]),
        ("message", &["read_messages", "send", "attachments"]),
        ("files", &["attachments"]),
        ("files_saved", &["attachments", "permission_always"]),
        ("saved", &["permission_always"]),
        ("echo", &["send", "attachments"]),
        ("prompt", &["send", "attachments"]),
        ("reply", &["answer_group"]),
        ("agent", &["set_agent"]),
        ("inbox", &["read_inbox", "retract"]),
        (
            "form",
            &["read_pending", "answer_group", "send", "attachments"],
        ),
        (
            "permission",
            &[
                "read_pending",
                "permission_once",
                "permission_always",
                "permission_reject",
                "send",
                "attachments",
            ],
        ),
    ] {
        let rig = contract_rig().await;
        let mut doc = operation_contract();
        let prompt = &mut doc["paths"]["/api/session/{sessionID}/prompt"]["post"];
        match mutation {
            "baseline" => {}
            "files" | "files_saved" => assert!(prompt["requestBody"]["content"]
                ["application/json"]["schema"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove("files")
                .is_some()),
            "echo" => {
                prompt["responses"]["200"]["content"]["application/json"]["schema"] =
                    json!({"type":"object","properties":{"sessionID":{"type":"string"}}})
            }
            "reply" => assert!(doc["components"]["schemas"]
                .as_object_mut()
                .unwrap()
                .remove("Form.Reply")
                .is_some()),
            path => {
                let key = if path == "saved" {
                    "/api/permission/saved".to_string()
                } else {
                    format!("/api/session/{{sessionID}}/{path}")
                };
                assert!(doc["paths"].as_object_mut().unwrap().remove(&key).is_some());
            }
        }
        if mutation == "files_saved" {
            assert!(doc["paths"]
                .as_object_mut()
                .unwrap()
                .remove("/api/permission/saved")
                .is_some());
        }
        fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
        let view = rig.view().await;
        for key in NativeOperationId::ALL
            .into_iter()
            .map(NativeOperationId::as_str)
            .chain(["attachments", "steer"])
        {
            let expected = !disabled.contains(&key) && !matches!(key, "steer" | "promote_inbox");
            assert_eq!(
                view["operationDecisions"][key]["allowed"], expected,
                "{mutation}: {key} {view}"
            );
        }
        let token = view["bindingToken"].as_str().unwrap();
        let revision = view["capabilityRevision"].as_str().unwrap();
        assert!(!token.is_empty() && !revision.is_empty(), "{mutation}");
        if mutation == "message" {
            // S6 诊断契约缺失，原窗动作入口在写准入阶段拒绝。
            assert_eq!(
                stage_state(&view, "S6"),
                ("fail".into(), Some(codes::OC_CONTRACT_MISSING.into()))
            );
            let (status, body) = rig.send(&view, "act_r3_no_readback").await.unwrap();
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["error"], codes::OC_GATE_SEMANTICS_UNPROVEN);
            assert_eq!(body["reasonCode"], codes::OC_GATE_SEMANTICS_UNPROVEN);
            for result in [&body, &rig.view().await] {
                assert_eq!(
                    stage_state(result, "S8"),
                    ("fail".into(), Some("preflight_blocked".into()))
                );
            }
            assert_no_contract_side_effects(&rig);
        }
        if matches!(
            mutation,
            "baseline" | "files" | "files_saved" | "form" | "permission"
        ) {
            let (status, body) = upload_native_attachment(
                &rig.app,
                SID,
                Some(&rig.id),
                "scope.txt",
                b"fixture",
                token,
                revision,
            )
            .await;
            if mutation == "baseline" {
                assert_eq!(status, StatusCode::OK);
            } else {
                assert_eq!(status, StatusCode::CONFLICT, "{mutation}");
                assert_eq!(body["error"], codes::OC_CONTRACT_MISSING, "{mutation}");
                assert_no_contract_side_effects(&rig);
                assert!(!rig
                    .root
                    .join("project/.tuvis-attachments/ses_r3_scope/scope.txt")
                    .exists());
            }
        }
        if matches!(mutation, "files" | "files_saved") {
            assert_eq!(
                stage_state(&view, "S6"),
                ("ok".into(), Some("ready".into()))
            );
            let (status, body) = rig.send(&view, "act_r3_text").await.unwrap();
            assert_eq!(status, 200, "{body}");
            assert_eq!(body["state"], "confirmed");
            assert_eq!(rig.writes(), 1);
        } else {
            assert_eq!(rig.writes(), 0);
        }
        rig.hub.stop_bridge().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_pending_before_claim() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let view = rig.view().await;
    let hold = rig.hub.arm_dispatch_final_pending_hold_for_tests();
    let action = rig.send(&view, "act_r3_pending_before_claim");
    tokio::time::timeout(Duration::from_secs(5), hold.started.notified())
        .await
        .unwrap();
    fs::write(rig.root.join("pending"), "").unwrap();
    hold.release.notify_one();
    let (_, receipt) = action.await.unwrap();
    assert_eq!(rig.writes(), 0, "{receipt}");
    assert_ne!(receipt["state"], "confirmed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_stop() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    for scenario in ["same", "switch-after", "switch-before"] {
        let rig = Rig::setup(false).await;
        fs::write(rig.root.join("no-send"), "").unwrap();
        fs::write(rig.root.join("busy"), "100").unwrap();
        fs::write(
            rig.root.join("sent"),
            json!({"id":"msg_original","type":"user","text":"fixture","time":{"created":100}})
                .to_string(),
        )
        .unwrap();
        let view = rig.view().await;
        assert_eq!(view["operationDecisions"]["send"]["allowed"], false);
        assert_eq!(view["operationDecisions"]["stop_session"]["allowed"], true);
        assert!(view["objectRevision"].is_string(), "{view}");
        if scenario == "switch-before" {
            // 正文仍滞留在原消息，正式 busy 戳已切换，旧点击不得中断新回合。
            fs::write(rig.root.join("busy"), "200").unwrap();
        } else if scenario == "switch-after" {
            fs::write(rig.root.join("switch-after"), "").unwrap();
        }
        let body = json!({"actionId":"act_r3_stop","sessionId":SID,"bindingToken":view["bindingToken"],"operation":{"kind":"stop_session"}});
        let (_, receipt) = post_action(
            &rig.app,
            Some(&rig.id),
            body,
            view["capabilityRevision"].as_str(),
            view["objectRevision"].as_str(),
            None,
        )
        .await;
        assert_eq!(
            rig.writes(),
            usize::from(scenario != "switch-before"),
            "{scenario}: {receipt}"
        );
        match scenario {
            "same" => assert_eq!(receipt["state"], "settled", "{receipt}"),
            "switch-after" => assert_eq!(receipt["state"], "unconfirmed", "{receipt}"),
            _ => assert_ne!(receipt["state"], "settled", "{receipt}"),
        }
        rig.hub.stop_bridge().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_contract_refresh() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = contract_rig().await;
    let original = rig.view().await;
    assert_eq!(original["operationDecisions"]["send"]["allowed"], true);
    let mut doc = operation_contract();
    assert!(doc["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/api/session/{sessionID}/form")
        .is_some());
    fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
    let (status, receipt) = rig.send(&original, "act_r3_contract_old").await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(receipt["error"], codes::OC_CONTRACT_MISSING);
    assert_eq!(receipt["reasonCode"], codes::OC_CONTRACT_MISSING);
    assert_no_contract_side_effects(&rig);
    let view = rig.view().await;
    assert_eq!(
        view["formsUnavailable"],
        codes::OC_CONTRACT_MISSING,
        "{view}"
    );
    assert_eq!(view["operationDecisions"]["send"]["allowed"], false);
    assert_eq!(
        view["operationDecisions"]["permission_once"]["allowed"],
        true
    );
    let uri = format!(
        "/m/api/v1/session-send-info?session_id={SID}&windowIdentity={}",
        rig.id
    );
    let (status, info) = get_json(&rig.app, &uri).await;
    assert_eq!(status, 200, "{info}");
    assert_eq!(info["injectable"], false, "{info}");
    assert_eq!(info["openCodeRouting"]["nativeOwned"], true);
    let mut restored = operation_contract();
    restored["info"]["description"] = json!("documentation only");
    fs::write(rig.root.join("contract"), restored.to_string()).unwrap();
    let current = rig.view().await;
    assert_eq!(current["operationDecisions"]["send"]["allowed"], true);
    assert_ne!(
        current["capabilityRevision"],
        original["capabilityRevision"]
    );
    let (status, info) = get_json(&rig.app, &uri).await;
    assert_eq!(status, 200, "{info}");
    assert_eq!(info["injectable"], true, "{info}");
    let (status, receipt) = rig.send(&current, "act_r3_contract_new").await.unwrap();
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "confirmed", "{receipt}");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_queue_keeps_frozen_contract() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let mut doc = operation_contract();
    doc["components"]["schemas"]["Session.Inbox.Delivery"]["enum"] = json!(["queue"]);
    doc["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]["delivery"]["enum"] = json!(["queue"]);
    fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
    fs::write(rig.root.join("busy"), "100").unwrap();
    fs::write(
        rig.root.join("sent"),
        json!({"id":"msg_original","type":"user","text":"busy","time":{"created":100}}).to_string(),
    )
    .unwrap();
    let view = rig.view().await;
    assert_eq!(view["operationDecisions"]["send"]["allowed"], true);
    assert_eq!(view["operationDecisions"]["steer"]["allowed"], false);
    let (status, receipt) = rig.send(&view, "act_r3_old_queue").await.unwrap();
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "queued", "{receipt}");
    assert_eq!(rig.writes(), 0);
    doc["info"]["description"] = json!("changed contract");
    fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
    fs::write(rig.root.join("idle"), "").unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    // 后台 1 Hz worker 可能已登记 Active 队首退避。直接调用它使用的同一逐窗回调，
    // 避免手动 tick 只跳过本轮扫描，仍完整执行原队列冻结校验和派发逻辑。
    let (scope, _) = rig
        .hub
        .store()
        .with(|conn| {
            crate::database::dao::opencode_outbox::windows_action_scope(conn, "act_r3_old_queue")
        })
        .unwrap()
        .unwrap();
    let epoch = rig.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
    let err = rig
        .hub
        .flush_outbox_scoped(&session, epoch, Some(&scope))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::OC_BINDING_STALE, "{err:?}");
    assert!(err.message.contains("frozen contract digest"));
    assert_eq!(rig.writes(), 0);
    let state: String = rig.hub.store().with(|conn| {
        conn.query_row(
            "SELECT state FROM opencode_native_actions WHERE action_id='act_r3_old_queue'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(state, "queued");
}

fn inbox_attachment_item() -> Value {
    json!({"id":"ibx-scope","sessionID":SID,"type":"user","time":{"created":111},
        "delivery":"queue","payload":{"text":"fixture","files":[{"data":"YWJj","mime":"text/plain",
            "source":{"type":"uri","uri":"file:///private.txt"},"name":"private.txt"}]}})
}

impl Rig {
    fn inbox_rows(&self, rows: Value) {
        fs::write(self.root.join("inbox"), rows.to_string()).unwrap();
    }

    async fn inbox_action(
        &self,
        view: &Value,
        id: &str,
        kind: &str,
        confirmations: &[&str],
    ) -> (StatusCode, Value) {
        self.inbox_action_as(view, id, kind, confirmations, COOKIE)
            .await
    }

    async fn inbox_action_as(
        &self,
        view: &Value,
        id: &str,
        kind: &str,
        confirmations: &[&str],
        cookie: &str,
    ) -> (StatusCode, Value) {
        let item = &view["inbox"][0];
        let mut req = Request::builder()
            .method("POST")
            .uri(format!(
                "/m/api/v1/opencode/actions?windowIdentity={}",
                self.id
            ))
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .header(
                "x-opencode-capability-revision",
                view["capabilityRevision"].as_str().unwrap(),
            )
            .header(
                "x-opencode-object-revision",
                item["objectRevision"].as_str().unwrap(),
            );
        for value in confirmations {
            req = req.header("x-opencode-inbox-attachment-confirmation", *value);
        }
        let body = json!({"actionId":id,"sessionId":SID,"bindingToken":view["bindingToken"],
            "operation":{"kind":kind,"itemId":item["id"]}});
        let response = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let receipt = serde_json::from_str(&body_str(response).await).unwrap_or(Value::Null);
        (status, receipt)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_projection_and_privacy() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let row = inbox_attachment_item();
    rig.inbox_rows(json!([row]));
    let original = rig.view().await;
    let item = &original["inbox"][0];
    assert_eq!(item["attachmentCount"], 1);
    assert_eq!(item["text"], "fixture");
    assert_eq!(item.as_object().unwrap().len(), 7);
    assert_eq!(item["retractReceiptAvailable"], false);
    let wire = original.to_string();
    for private in ["YWJj", "private.txt", "file:///", "text/plain"] {
        assert!(!wire.contains(private));
    }
    let revision = &item["objectRevision"];
    assert!(revision.is_string());
    assert_eq!(&rig.view().await["inbox"][0]["objectRevision"], revision);
    for (path, value) in [
        ("/payload/files/0/data", json!("ZGVm")),
        ("/time/created", json!(112)),
        ("/payload/text", json!("")),
        ("/delivery", json!("steer")),
    ] {
        let mut changed = row.clone();
        *changed.pointer_mut(path).unwrap() = value;
        rig.inbox_rows(json!([changed]));
        let view = rig.view().await;
        assert_eq!(view["inbox"][0]["attachmentCount"], 1);
        assert_ne!(&view["inbox"][0]["objectRevision"], revision, "{path}");
    }
    let mut pair = row.clone();
    pair["payload"]["files"]
        .as_array_mut()
        .unwrap()
        .push(json!({"mime":"text/plain","data":"ZGVm","source":{"type":"inline"}}));
    rig.inbox_rows(json!([pair]));
    let before = rig.view().await;
    pair["payload"]["files"].as_array_mut().unwrap().reverse();
    rig.inbox_rows(json!([pair]));
    let after = rig.view().await;
    assert_eq!(after["inbox"][0]["attachmentCount"], 2);
    assert_ne!(
        before["inbox"][0]["objectRevision"],
        after["inbox"][0]["objectRevision"]
    );
    let mut empty = row.clone();
    empty["payload"]["files"] = json!([]);
    rig.inbox_rows(json!([empty]));
    assert_eq!(rig.view().await["inbox"][0]["attachmentCount"], 0);
    for (path, value) in [
        ("/payload/files", Value::Null),
        ("/payload/files", json!({})),
        ("/payload/files", json!([{}])),
        ("/payload/files/0/data", json!("?")),
        ("/payload/files/0/source", json!({"type":"uri"})),
        ("/payload/text", Value::Null),
        ("/sessionID", json!("ses_other")),
        ("/id", json!(" ")),
    ] {
        let mut bad = row.clone();
        *bad.pointer_mut(path).unwrap() = value;
        rig.inbox_rows(json!([bad]));
        let view = rig.view().await;
        assert_eq!(view["inbox"], json!([]), "{path}");
        assert!(view["inboxUnavailable"].is_string());
        assert_eq!(view["operationDecisions"]["send"]["allowed"], true);
    }
    let mut conflict = row.clone();
    conflict["files"] = json!([]);
    let mut text_conflict = row.clone();
    text_conflict["text"] = json!("other");
    for bad in [
        json!([row, row]),
        json!([row,{"id":"ibx-scope","type":"synthetic"}]),
        json!([conflict]),
        json!([text_conflict]),
    ] {
        rig.inbox_rows(bad);
        assert_eq!(rig.view().await["inbox"], json!([]));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_confirmation_and_same_action_replay() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let mut row = inbox_attachment_item();
    row["payload"]["text"] = json!("");
    let mut other = row.clone();
    other["id"] = json!("ibx-other");
    rig.inbox_rows(json!([row, other]));
    let view = rig.view().await;
    let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
    for (i, (kind, headers, expected)) in [
        ("retract", vec![], 409),
        ("retract", vec!["wrong"], 409),
        (
            "retract",
            vec![view["inbox"][1]["objectRevision"].as_str().unwrap()],
            409,
        ),
        ("retract", vec![rev, rev], 400),
        ("promote_inbox", vec![rev], 400),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, receipt) = rig
            .inbox_action(&view, &format!("act_bad_inbox_{i}"), kind, &headers)
            .await;
        assert_eq!(rig.writes(), 0, "{i} {receipt}");
        assert_eq!(status, expected, "{i} {receipt}");
    }
    let (status, receipt) = rig
        .inbox_action(&view, "act_inbox_ok", "retract", &[rev])
        .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed");
    assert_eq!(rig.writes(), 1);
    for headers in [vec![], vec![rev, rev]] {
        let (status, again) = rig
            .inbox_action(&view, "act_inbox_ok", "retract", &headers)
            .await;
        assert_eq!(status, 200, "{again}");
        assert_eq!(again["state"], "unconfirmed");
        assert_eq!(rig.writes(), 1);
    }
    let response = rig
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/m/api/v1/opencode/actions/act_inbox_ok/verify")
                .header("cookie", COOKIE)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let verified: Value = serde_json::from_str(&body_str(response).await).unwrap();
    assert_eq!(verified["state"], "unconfirmed");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_stale_unpublished_click_never_deletes() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let row = inbox_attachment_item();
    fs::write(rig.root.join("busy"), "100").unwrap();
    for (index, case) in [
        "text",
        "file",
        "delivery",
        "missing",
        "duplicate",
        "foreign",
        "consumed",
        "busy",
        "read",
    ]
    .into_iter()
    .enumerate()
    {
        rig.inbox_rows(json!([row]));
        let view = rig.view().await;
        let mut changed = row.clone();
        match case {
            "text" => changed["payload"]["text"] = json!("other"),
            "file" => changed["payload"]["files"][0]["data"] = json!("ZGVm"),
            "delivery" => changed["delivery"] = json!("steer"),
            "foreign" => changed["sessionID"] = json!("ses_other"),
            "consumed" => fs::write(
                rig.root.join("sent"),
                json!({"type":"user","id":"ibx-scope","text":"fixture","time":{"created":121}})
                    .to_string(),
            )
            .unwrap(),
            "busy" => fs::write(rig.root.join("busy"), "200").unwrap(),
            "read" | "missing" | "duplicate" => {}
            _ => unreachable!(),
        }
        rig.inbox_rows(match case {
            "missing" => json!([]),
            "duplicate" => json!([row, row]),
            "read" => Value::Null,
            _ => json!([changed]),
        });
        let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
        let id = format!("act_inbox_changed_{index}");
        let (status, receipt) = rig.inbox_action(&view, &id, "retract", &[rev]).await;
        assert_eq!(rig.writes(), 0, "{case} {receipt}");
        assert_eq!(status, 409, "{case} {receipt}");
        let _ = fs::remove_file(rig.root.join("sent"));
    }
    rig.inbox_rows(json!([{"id":"ibx-scope","type":"user","text":"fixture","delivery":"queue"}]));
    let view = rig.view().await;
    assert_eq!(view["inbox"][0]["attachmentCount"], 0);
    let (status, receipt) = rig
        .inbox_action(&view, "act_inbox_restored", "retract", &[])
        .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_change_after_reserve_before_claim() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    for (index, case) in ["file", "busy", "consumed"].into_iter().enumerate() {
        let mut row = inbox_attachment_item();
        rig.inbox_rows(json!([row]));
        let view = rig.view().await;
        let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
        let hold = rig.hub.arm_dispatch_preclaim_hold_for_tests();
        let id = format!("act_inbox_race_{index}");
        let headers = [rev];
        let action = rig.inbox_action(&view, &id, "retract", &headers);
        let mutation = async {
            tokio::time::timeout(Duration::from_secs(5), hold.started.notified())
                .await
                .unwrap();
            match case {
                "file" => {
                    row["payload"]["files"][0]["data"] = json!("ZGVm");
                    rig.inbox_rows(json!([row]));
                }
                "busy" => fs::write(rig.root.join("busy"), "300").unwrap(),
                "consumed" => fs::write(
                    rig.root.join("sent"),
                    json!({"type":"user","id":"ibx-scope","text":"fixture","time":{"created":121}})
                        .to_string(),
                )
                .unwrap(),
                _ => unreachable!(),
            }
            hold.release.notify_one();
        };
        let ((status, receipt), ()) = tokio::join!(action, mutation);
        assert_eq!(rig.writes(), 0, "{case} {receipt}");
        assert_eq!(status, 409, "{receipt}");
        let record = rig.hub.action(DEV_ID, &id).await.unwrap();
        assert_eq!(
            record.state,
            crate::services::opencode_native::types::ActionState::NotSent
        );
        assert_eq!(record.reason_code.as_deref(), Some("binding_stale"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_verified_item_does_not_require_unrelated_history() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    for scenario in ["no_messages", "partial"] {
        let rig = Rig::setup(false).await;
        if scenario == "no_messages" {
            let mut doc = operation_contract();
            assert!(doc["paths"]
                .as_object_mut()
                .unwrap()
                .remove("/api/session/{sessionID}/message")
                .is_some());
            fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
        } else {
            fs::write(
                rig.root.join("mode-page"),
                json!({
                    "data":[{"id":"msg_other","type":"user","text":"old","time":{"created":1}}],
                    "cursor":{"previous":null,"next":"more"}
                })
                .to_string(),
            )
            .unwrap();
        }
        rig.inbox_rows(json!([inbox_attachment_item()]));
        let view = rig.view().await;
        assert_eq!(
            view["operationDecisions"]["read_messages"]["allowed"],
            scenario != "no_messages"
        );
        assert_eq!(view["operationDecisions"]["read_inbox"]["allowed"], true);
        assert_eq!(view["operationDecisions"]["retract"]["allowed"], true);
        assert_eq!(view["complete"], false);
        let rev = view["inbox"][0]["objectRevision"]
            .as_str()
            .expect("原会话时间和待发项可证时，应提供该项的操作修订");
        let (status, receipt) = rig
            .inbox_action(&view, "act_inbox_history", "retract", &[rev])
            .await;
        assert_eq!(status, 200, "{scenario} {receipt}");
        assert_eq!(receipt["state"], "unconfirmed");
        assert_eq!(rig.writes(), 1);
        rig.hub.stop_bridge().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_shared_item_is_read_only_even_with_confirmation() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    rig.inbox_rows(json!([inbox_attachment_item()]));
    let (view, _, _) = rig.shared_views().await;
    assert_eq!(view["operationDecisions"]["read_inbox"]["allowed"], true);
    assert_eq!(view["operationDecisions"]["retract"]["allowed"], false);
    assert_eq!(view["inbox"][0]["attachmentCount"], 1);
    let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
    let (status, receipt) = rig
        .inbox_action(&view, "act_inbox_shared", "retract", &[rev])
        .await;
    assert_eq!(status, 409, "{receipt}");
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_unstarted_requires_strict_empty_page() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    fs::write(rig.root.join("healthy"), "").unwrap();
    rig.inbox_rows(json!([inbox_attachment_item()]));
    for page in [
        json!({"data":[],"cursor":{"previous":"before","next":null}}),
        json!({"data":[],"cursor":{"previous":null,"next":"after"}}),
        json!({"error":"denied"}),
    ] {
        fs::write(rig.root.join("mode-page"), page.to_string()).unwrap();
        let view = rig.view().await;
        assert_eq!(view["inbox"][0]["attachmentCount"], 1);
        assert!(view["inbox"][0].get("objectRevision").is_none());
    }
    fs::remove_file(rig.root.join("mode-page")).unwrap();
    let view = rig.view().await;
    let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
    let (status, receipt) = rig
        .inbox_action(&view, "act_inbox_unstarted", "retract", &[rev])
        .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_sealed_retract_uses_one_connection() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    for scenario in ["file", "busy", "denied", "same"] {
        rig.inbox_rows(json!([inbox_attachment_item()]));
        let view = rig.view().await;
        let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
        let trace = rig.root.join("sealed-inbox-trace");
        fs::write(&trace, "").unwrap();
        fs::write(rig.root.join("sealed-inbox-case"), scenario).unwrap();
        let (status, receipt) = rig
            .inbox_action(&view, &format!("act_sealed_{scenario}"), "retract", &[rev])
            .await;
        fs::remove_file(rig.root.join("sealed-inbox-case")).unwrap();
        assert_eq!(
            rig.writes(),
            usize::from(scenario == "same"),
            "{scenario} {receipt}"
        );
        if scenario == "same" {
            assert_eq!(status, 200, "{receipt}");
            assert_eq!(receipt["state"], "unconfirmed");
        } else {
            assert!(!status.is_success(), "{scenario} {receipt}");
        }
        let mut expected = vec!["GET ses_r3_scope", "GET message"];
        if scenario != "denied" {
            expected.push("GET inbox");
        }
        if scenario == "same" {
            expected.push("DELETE ibx-scope");
        }
        assert_eq!(
            fs::read_to_string(&trace)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            expected,
            "{scenario}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_f1_session_error_never_signs_item() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    rig.inbox_rows(json!([inbox_attachment_item()]));
    for shape in ["envelope", "body", "null"] {
        fs::write(rig.root.join("inbox-session-error"), shape).unwrap();
        let view = rig.view().await;
        assert_eq!(view["inbox"][0]["attachmentCount"], 1);
        assert_eq!(
            view["inbox"][0]["objectRevision"].is_string(),
            shape == "null",
            "{shape}"
        );
    }
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_f1_sealed_session_denial_prevents_delete() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    for (i, shape) in ["error-envelope", "error-body", "error-null"]
        .into_iter()
        .enumerate()
    {
        rig.inbox_rows(json!([inbox_attachment_item()]));
        let view = rig.view().await;
        let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
        fs::write(rig.root.join("sealed-inbox-case"), shape).unwrap();
        let id = format!("act_inbox_f1_error_{i}");
        let (status, receipt) = rig.inbox_action(&view, &id, "retract", &[rev]).await;
        fs::remove_file(rig.root.join("sealed-inbox-case")).unwrap();
        assert_eq!(
            rig.writes(),
            usize::from(shape == "error-null"),
            "{shape} {receipt}"
        );
        if shape == "error-null" {
            assert_eq!(status, 200, "{receipt}");
        } else {
            assert!(!status.is_success(), "{receipt}");
            let record = rig.hub.action(DEV_ID, &id).await.unwrap();
            assert_eq!(
                record.state,
                crate::services::opencode_native::types::ActionState::NotSent
            );
            assert!(record.reason_code.is_some());
        }
    }
}

const INBOX_OTHER_COOKIE: &str = "mam_device=dev-e1-other";

async fn inbox_other_view(rig: &Rig) -> Value {
    let req = Request::builder()
        .uri(format!(
            "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
            rig.id
        ))
        .header("cookie", INBOX_OTHER_COOKIE)
        .body(Body::empty())
        .unwrap();
    let resp = rig.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    serde_json::from_str(&body_str(resp).await).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_f1_two_devices_cannot_claim_same_item_twice() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    rig.hub.store().with(|c| {
        persist_device(
            c,
            &NewDevice {
                id: "dev-e1-other".into(),
                name: "other".into(),
                ua: "other-browser".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap()
    });
    rig.inbox_rows(json!([inbox_attachment_item()]));
    fs::write(rig.root.join("inbox-refused"), "").unwrap();
    fs::write(rig.root.join("hold-next-delete"), "").unwrap();
    let a = rig.view().await;
    let a_headers = [a["inbox"][0]["objectRevision"].as_str().unwrap()];
    let hold = rig.hub.arm_dispatch_preclaim_hold_for_tests();
    let a_action = rig.inbox_action(&a, "act_e1_racing_a", "retract", &a_headers);
    tokio::pin!(a_action);
    tokio::select! {
        result=&mut a_action=>panic!("第一次预留应通过 {result:?}"),
        _=hold.started.notified()=>{}
    }
    let b = inbox_other_view(&rig).await;
    let b_headers = [b["inbox"][0]["objectRevision"].as_str().unwrap()];
    let b_action = rig.inbox_action_as(
        &b,
        "act_e1_racing_b",
        "retract",
        &b_headers,
        INBOX_OTHER_COOKIE,
    );
    tokio::pin!(b_action);
    tokio::select! {
        result=&mut b_action=>panic!("尚未认领的预留不能阻断另一项认领 {result:?}"),
        _=until(||rig.root.join("delete-in-flight").exists())=>{}
    }
    hold.release.notify_one();
    let (status, receipt) = tokio::time::timeout(Duration::from_secs(6), &mut a_action)
        .await
        .unwrap();
    fs::write(rig.root.join("finish-delete"), "").unwrap();
    let (b_status, b_receipt) = b_action.await;
    assert_eq!(b_status, 200, "{b_receipt}");
    assert_eq!(b_receipt["state"], "unconfirmed");
    assert_eq!(rig.writes(), 1, "{receipt}");
    assert_eq!(status, 409, "{receipt}");
    for hidden in ["dev-e1-other", "act_e1_racing_b", "ibx-scope", "fixture"] {
        assert!(!receipt.to_string().contains(hidden));
    }
    let row = rig.hub.action(DEV_ID, "act_e1_racing_a").await.unwrap();
    assert_eq!(
        row.state,
        crate::services::opencode_native::types::ActionState::NotSent
    );
    assert!(row.reason_code.is_some());
    // 当前设备放弃只解除自己的屏障。另一设备不能借新的回合或条目修订绕过同项保护。
    rig.hub
        .abandon_unconfirmed("dev-e1-other", "act_e1_racing_b")
        .await
        .unwrap();
    let mut changed = inbox_attachment_item();
    changed["payload"]["files"][0]["data"] = json!("ZGVm");
    rig.inbox_rows(json!([changed]));
    fs::write(rig.root.join("busy"), "300").unwrap();
    let other = rig.view().await;
    assert_ne!(
        a["inbox"][0]["objectRevision"],
        other["inbox"][0]["objectRevision"]
    );
    let rev = other["inbox"][0]["objectRevision"].as_str().unwrap();
    let (status, receipt) = rig
        .inbox_action(&other, "act_e1_retry_a", "retract", &[rev])
        .await;
    assert_eq!(status, 409, "{receipt}");
    assert_eq!(rig.writes(), 1);
    // 即使提交者碰巧选用了另一属主的 ID，也不能从应答判断这是不是防重的那一行。
    let (foreign_status, foreign) = rig
        .inbox_action(&other, "act_e1_racing_b", "retract", &[rev])
        .await;
    assert_eq!(foreign_status, status);
    assert_eq!(foreign, receipt);
    assert_eq!(rig.writes(), 1);
    // 同代同 SID 的其他原项可独立撤回。
    let mut independent = inbox_attachment_item();
    independent["id"] = json!("ibx-free");
    rig.inbox_rows(json!([independent, inbox_attachment_item()]));
    let view = rig.view().await;
    let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
    let (status, receipt) = rig
        .inbox_action(&view, "act_e1_other", "retract", &[rev])
        .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(rig.writes(), 2);
    assert_eq!(
        fs::read_to_string(rig.root.join("writes"))
            .unwrap()
            .lines()
            .filter(|l| l.ends_with("/ibx-scope"))
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_f1_prior_click_cannot_borrow_later_recovery() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    fs::write(rig.root.join("inbox-refused"), "").unwrap();
    for (index, case) in ["abandon", "settle", "key", "revision"]
        .into_iter()
        .enumerate()
    {
        let before = rig.writes();
        rig.inbox_rows(json!([inbox_attachment_item()]));
        let a = rig.view().await;
        let a_headers = [a["inbox"][0]["objectRevision"].as_str().unwrap()];
        let hold = rig.hub.arm_dispatch_preclaim_hold_for_tests();
        let a_id = format!("act_e1_prior_{case}");
        let a_action = rig.inbox_action(&a, &a_id, "retract", &a_headers);
        tokio::pin!(a_action);
        tokio::select! {
            result=&mut a_action=>panic!("预留应通过 {case} {result:?}"),
            _=hold.started.notified()=>{}
        }
        if index < 2 {
            let b = rig.view().await;
            let rev = b["inbox"][0]["objectRevision"].as_str().unwrap();
            let b_id = format!("act_e1_later_{case}");
            let (status, receipt) = rig.inbox_action(&b, &b_id, "retract", &[rev]).await;
            assert_eq!(status, 200, "{receipt}");
            assert_eq!(receipt["state"], "unconfirmed");
            assert_eq!(rig.writes(), before + 1);
            if case == "abandon" {
                let result = rig.hub.abandon_unconfirmed(DEV_ID, &b_id).await.unwrap();
                assert_eq!(result.reason_code.as_deref(), Some("user_abandoned"));
            } else {
                // 后到的动作已由同 ID 正式消息结案。正在等待的旧页随后再读到滞后的空消息页。
                fs::write(
                    rig.root.join("sent"),
                    json!({"id":"ibx-scope","type":"user","text":"fixture","time":{"created":121}})
                        .to_string(),
                )
                .unwrap();
                let result = rig.hub.windows_verify_action(DEV_ID, &b_id).await.unwrap();
                assert_eq!(
                    result.reason_code.as_deref(),
                    Some("delivered_before_retract")
                );
                fs::remove_file(rig.root.join("sent")).unwrap();
            }
        } else {
            let sql = if case == "key" {
                "UPDATE opencode_native_actions SET request_key='changed' WHERE action_id=?1"
            } else {
                "UPDATE opencode_native_actions SET object_revision='changed' WHERE action_id=?1"
            };
            assert_eq!(
                rig.hub.store().with(|c| c.execute(sql, [&a_id]).unwrap()),
                1
            );
        }
        hold.release.notify_one();
        let (status, receipt) = a_action.await;
        assert_eq!(
            rig.writes(),
            before + usize::from(index < 2),
            "{case} {receipt}"
        );
        assert_eq!(status, 409, "{case} {receipt}");
        let row = rig.hub.action(DEV_ID, &a_id).await.unwrap();
        assert_eq!(
            row.state,
            crate::services::opencode_native::types::ActionState::NotSent
        );
        assert!(row.reason_code.is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_f1_old_window_owner_can_check_and_abandon_by_id() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(false).await;
    rig.inbox_rows(json!([inbox_attachment_item()]));
    fs::write(rig.root.join("inbox-refused"), "").unwrap();
    let view = rig.view().await;
    let rev = view["inbox"][0]["objectRevision"].as_str().unwrap();
    let id = "act_e1_closed_origin";
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[rev]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed");
    rig.a.close();
    *rig.b.sid.lock().unwrap() = SID.into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let windows = rig.hub.windows_opened_sessions_checked(SID).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].pid, rig.b.pid);
    let (status, items) = get_json(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/actions?sessionId={SID}&windowIdentity={}",
            windows[0].identity
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert!(!items.to_string().contains(id));
    let path = format!("/m/api/v1/opencode/actions/{id}");
    let (status, action) = get_json(&rig.app, &path).await;
    assert_eq!(status, 200);
    assert_eq!(action["state"], "unconfirmed");
    for op in ["verify", "abandon-unconfirmed"] {
        let response = rig
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("{path}/{op}"))
                    .header("cookie", COOKIE)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let result: Value = serde_json::from_str(&body_str(response).await).unwrap();
        assert_eq!(result["state"], "unconfirmed");
        if op == "abandon-unconfirmed" {
            assert_eq!(result["reasonCode"], "user_abandoned");
        }
    }
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_f2_unresolved_at_click_cannot_borrow_abandon_during_contract() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    fs::write(rig.root.join("inbox-refused"), "").unwrap();
    rig.inbox_rows(json!([inbox_attachment_item()]));
    let original = rig.view().await;
    let rev = original["inbox"][0]["objectRevision"].as_str().unwrap();
    let (status, receipt) = rig
        .inbox_action(&original, "act_early_b", "retract", &[rev])
        .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed");
    let view = rig.view().await;
    let headers = [view["inbox"][0]["objectRevision"].as_str().unwrap()];
    let hold = rig.root.join("hold-second-contract");
    let entered = rig.root.join("second-contract-entered");
    fs::write(&hold, "").unwrap();
    let action = rig.inbox_action(&view, "act_early_a", "retract", &headers);
    tokio::pin!(action);
    let early = tokio::select! {
        result=&mut action=>{assert!(!entered.exists());Some(result)}
        _=until(||entered.exists())=>None
    };
    let abandoned = rig
        .hub
        .abandon_unconfirmed(DEV_ID, "act_early_b")
        .await
        .unwrap();
    assert_eq!(abandoned.reason_code.as_deref(), Some("user_abandoned"));
    fs::remove_file(hold).unwrap();
    let (status, receipt) = match early {
        Some(result) => result,
        None => action.await,
    };
    assert_eq!(rig.writes(), 1, "{receipt}");
    assert_eq!(status, 409, "{receipt}");
    assert_eq!(receipt["reasonCode"], "OC_ACTION_CONFLICT");
    // 同 ID 的原回执和明确放弃后重新发起的新意图均保持可达。
    let (status, replay) = rig
        .inbox_action(&original, "act_early_b", "retract", &[])
        .await;
    assert_eq!(status, 200, "{replay}");
    assert_eq!(replay["reasonCode"], "user_abandoned");
    assert_eq!(rig.writes(), 1);
    let next = rig.view().await;
    let rev = next["inbox"][0]["objectRevision"].as_str().unwrap();
    let (status, receipt) = rig
        .inbox_action(&next, "act_early_fresh", "retract", &[rev])
        .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(rig.writes(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e1_f2_new_claim_finished_during_contract_is_item_scoped() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    fs::write(rig.root.join("inbox-refused"), "").unwrap();
    fs::write(rig.root.join("hold-one-contract"), "").unwrap();
    let mut other = inbox_attachment_item();
    other["id"] = json!("ibx-free");
    rig.inbox_rows(json!([inbox_attachment_item(), other]));
    // 先确立正式路由，确保本例只验证同项历史变化。
    let original = rig.view().await;
    let rev = original["inbox"][0]["objectRevision"].as_str().unwrap();
    let (status, receipt) = rig
        .inbox_action(&original, "act_early_seed", "retract", &[rev])
        .await;
    assert_eq!(status, 200, "{receipt}");
    rig.hub
        .abandon_unconfirmed(DEV_ID, "act_early_seed")
        .await
        .unwrap();
    for (index, case) in ["different", "settled", "abandoned"]
        .into_iter()
        .enumerate()
    {
        let same = case != "different";
        let before = rig.writes();
        let view = rig.view().await;
        let headers = [view["inbox"][0]["objectRevision"].as_str().unwrap()];
        let hold = rig.root.join("hold-second-contract");
        let entered = rig.root.join("second-contract-entered");
        fs::write(&hold, "").unwrap();
        let id = format!("act_waiting_{index}");
        let action = rig.inbox_action(&view, &id, "retract", &headers);
        tokio::pin!(action);
        tokio::select! {
            result=&mut action=>panic!("request ended before the contract read ({result:?})"),
            _=until(||entered.exists())=>{}
        }
        let b_id = format!("act_later_{index}");
        let mut later = view.clone();
        if !same {
            later["inbox"].as_array_mut().unwrap().swap(0, 1);
        }
        let rev = later["inbox"][0]["objectRevision"].as_str().unwrap();
        let (status, b) = rig.inbox_action(&later, &b_id, "retract", &[rev]).await;
        assert_eq!(status, 200, "{b}");
        assert_eq!(b["state"], "unconfirmed");
        assert_eq!(rig.writes(), before + 1);
        if case == "settled" {
            fs::write(
                rig.root.join("sent"),
                json!({"id":"ibx-scope","type":"user","text":"fixture","time":{"created":121}})
                    .to_string(),
            )
            .unwrap();
            let result = rig.hub.windows_verify_action(DEV_ID, &b_id).await.unwrap();
            assert_eq!(
                result.reason_code.as_deref(),
                Some("delivered_before_retract")
            );
            fs::remove_file(rig.root.join("sent")).unwrap();
        } else {
            rig.hub.abandon_unconfirmed(DEV_ID, &b_id).await.unwrap();
        }
        fs::remove_file(hold).unwrap();
        let (status, receipt) = action.await;
        fs::remove_file(entered).unwrap();
        assert_eq!(
            rig.writes(),
            before + 1 + usize::from(!same),
            "{same} {receipt}"
        );
        if same {
            assert_eq!(status, 409, "{receipt}");
            assert_eq!(receipt["reasonCode"], "OC_ACTION_CONFLICT");
        } else {
            assert_eq!(status, 200, "{receipt}");
            rig.hub.abandon_unconfirmed(DEV_ID, &id).await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_without_send() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    for op in ["set_agent", "retract", "reject", "always"] {
        let rig = Rig::setup(false).await;
        fs::write(rig.root.join("no-send"), "").unwrap();
        fs::write(rig.root.join("inbox"), "").unwrap();
        if matches!(op, "reject" | "always") {
            fs::write(rig.root.join("pending"), "").unwrap();
        }
        let view = rig.view().await;
        assert_eq!(view["operationDecisions"]["send"]["allowed"], false);
        let item = &view["inbox"][0];
        assert_eq!(item["id"], "ibx-scope");
        let (operation, revision) = match op {
            "set_agent" => (json!({"kind":op,"agent":"plan"}), None),
            "retract" => (
                json!({"kind":op,"itemId":item["id"]}),
                item["objectRevision"].as_str(),
            ),
            _ => {
                let permission = view["pending"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["id"] == "perm-scope")
                    .unwrap();
                (
                    json!({"kind":"decide","requestId":permission["id"],"contextToken":permission["context_token"],"decision":op}),
                    permission["objectRevision"].as_str(),
                )
            }
        };
        let body = json!({"actionId":"act_r3_no_send","sessionId":SID,"bindingToken":view["bindingToken"],"operation":operation});
        let (status, receipt) = post_action(
            &rig.app,
            Some(&rig.id),
            body,
            view["capabilityRevision"].as_str(),
            revision,
            None,
        )
        .await;
        assert_eq!(status, 200, "{op}: {receipt}");
        assert_eq!(rig.writes(), 1, "{op}: {receipt}");
        if op == "retract" {
            assert!(!rig.root.join("inbox").exists());
            assert_eq!(receipt["state"], "unconfirmed");
        } else {
            let payload: Value =
                serde_json::from_slice(&fs::read(rig.root.join("payload")).unwrap()).unwrap();
            if op == "set_agent" {
                assert_eq!(payload["agent"], "plan");
            } else {
                assert_eq!(payload["decision"], op);
                assert_ne!(receipt["state"], "confirmed", "{op}: {receipt}");
            }
        }
        rig.hub.stop_bridge().await;
    }
}

fn e2_item() -> Value {
    json!({"id":"msg_e2","sessionID":SID,"type":"user","time":{"created":111},
        "delivery":"queue","payload":{"text":"current"}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_preexisting_event_cannot_settle_another_action() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("inbox-stream"), "old").unwrap();
    let before = rig.view().await;
    let (mut changes, _subscription) = rig
        .hub
        .windows_readonly_watch(
            &make_session(SID, &rig.root.join("project"), rig.a.pid),
            before["bindingToken"].as_str().unwrap(),
        )
        .unwrap();
    rig.inbox_rows(json!([e2_item()]));
    until(|| rig.root.join("watch-read").exists()).await;
    tokio::time::timeout(Duration::from_secs(5), changes.changed())
        .await
        .unwrap()
        .unwrap();
    let view = rig.view().await;
    let (status, receipt) = rig.inbox_action(&view, "act_e2_old", "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(rig.writes(), 1);
    assert_eq!(receipt["state"], "unconfirmed", "{receipt}");
}

impl Rig {
    fn e2_setup(&self, mode: &str) {
        let mut doc: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/per-op-full.json"
        ))
        .unwrap();
        fs::write(
            self.root.join("base-seq"),
            (7 + 3 * self.writes()).to_string(),
        )
        .unwrap();
        let fragment: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/retract-receipt-2.6.6.json"
        ))
        .unwrap();
        for pointer in ["/paths", "/components/schemas"] {
            doc.pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .extend(
                    fragment
                        .pointer(pointer)
                        .unwrap()
                        .as_object()
                        .unwrap()
                        .clone(),
                );
        }
        fs::write(self.root.join("contract"), doc.to_string()).unwrap();
        fs::write(self.root.join("receipt-enabled"), "").unwrap();
        fs::write(self.root.join("inbox-stream"), mode).unwrap();
        let mut row = e2_item();
        row["time"]["created"] = json!(111 + self.writes());
        self.inbox_rows(json!([row]));
    }

    async fn e2_verify(&self, id: &str) -> Value {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/m/api/v1/opencode/actions/{id}/verify"))
                    .header("cookie", COOKIE)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        serde_json::from_str(&body_str(response).await).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_current_event_after_late_open() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("after");
    let view = rig.view().await;
    let id = "act_e2_confirm";
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert!(rig.root.join("after-log").exists(), "{receipt}");
    assert_eq!(receipt["state"], "settled", "{receipt}");
    assert_eq!(receipt["reasonCode"], "inbox_cancelled");
    assert_eq!(rig.e2_verify(id).await["reasonCode"], "inbox_cancelled");
    assert_eq!(
        rig.inbox_action(&view, id, "retract", &[]).await.1["reasonCode"],
        "inbox_cancelled"
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_failed_reads_then_owner_verify_only() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    let id = "act_e2_verify";
    let bad = rig.root.join("bad-readback");
    fs::write(&bad, "inbox").unwrap();
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed", "{receipt}");
    for shape in ["inbox-error", "message", "message-error"] {
        fs::write(&bad, shape).unwrap();
        let check = rig.e2_verify(id).await;
        assert_eq!(check["state"], "unconfirmed", "{shape} {check}");
    }
    fs::remove_file(&bad).unwrap();
    let check = rig.e2_verify(id).await;
    assert_eq!(check["reasonCode"], "inbox_cancelled", "{check}");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_delivery_wins_over_matching_event() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    fs::write(rig.root.join("bad-readback"), "delivered").unwrap();
    let (status, receipt) = rig
        .inbox_action(&view, "act_e2_delivered", "retract", &[])
        .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(
        receipt["reasonCode"], "delivered_before_retract",
        "{receipt}"
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_conflicts_never_authorize_recovery_or_resend() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let cases = [
        "other",
        "gap",
        "repeat",
        "disconnect",
        "replay-old",
        "reject-e2",
        "lost-e2",
        "log-moved",
        "reused",
        "non-user",
    ];
    for (i, mode) in cases.into_iter().enumerate() {
        rig.e2_setup(mode);
        let fault = rig.root.join(if matches!(mode, "reused" | "non-user") {
            "bad-readback"
        } else {
            mode
        });
        fs::write(&fault, mode).unwrap();
        let view = rig.view().await;
        let id = format!("act_e2_conflict_{i}");
        let (status, receipt) = rig.inbox_action(&view, &id, "retract", &[]).await;
        assert_eq!(status, 200, "{mode} {receipt}");
        assert_eq!(receipt["state"], "unconfirmed", "{mode} {receipt}");
        assert_eq!(rig.e2_verify(&id).await["state"], "unconfirmed", "{mode}");
        assert_eq!(
            rig.inbox_action(&view, &id, "retract", &[]).await.1["state"],
            "unconfirmed"
        );
        assert_eq!(rig.writes(), i + 1);
        let abandoned = rig.hub.abandon_unconfirmed(DEV_ID, &id).await.unwrap();
        assert_eq!(abandoned.reason_code.as_deref(), Some("user_abandoned"));
        fs::remove_file(&fault).unwrap();
        assert_eq!(
            rig.e2_verify(&id).await["reasonCode"],
            "user_abandoned",
            "{mode}"
        );
        for name in ["deleted", "before-log", "watch-open"] {
            fs::remove_file(rig.root.join(name)).unwrap();
        }
    }
    rig.e2_setup("current");
    let view = rig.view().await;
    let (status, receipt) = rig.inbox_action(&view, "act_e2_new", "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["reasonCode"], "inbox_cancelled", "{receipt}");
    assert_eq!(rig.writes(), cases.len() + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_restarted_client_cannot_recover_event_or_redeliver() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    let id = "act_e2_restart";
    fs::write(rig.root.join("bad-readback"), "inbox-error").unwrap();
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed", "{receipt}");
    rig.hub
        .evict_scope_source_for_tests(view["bindingToken"].as_str().unwrap());
    fs::remove_file(rig.root.join("bad-readback")).unwrap();
    let _new = rig.view().await;
    assert_eq!(rig.e2_verify(id).await["state"], "unconfirmed");
    assert_eq!(
        rig.inbox_action(&view, id, "retract", &[]).await.1["state"],
        "unconfirmed"
    );
    assert_eq!(rig.writes(), 1);
    assert_eq!(
        rig.hub
            .abandon_unconfirmed(DEV_ID, id)
            .await
            .unwrap()
            .reason_code
            .as_deref(),
        Some("user_abandoned")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_latest_delivery_cannot_turn_into_a_future_cancel() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    let id = "act_e2_latest";
    fs::write(rig.root.join("bad-readback"), "latest").unwrap();
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    fs::remove_file(rig.root.join("bad-readback")).unwrap();
    let checked = rig.e2_verify(id).await;
    assert_eq!(
        checked["reasonCode"], "delivered_before_retract",
        "{receipt} {checked}"
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f1_valid_error_history_is_not_read_failure() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let error = json!({"type":"fixture","message":"historical failure","status":503});
    let page = json!({"data":[
      {"type":"idle","id":"msg_idle","time":{"created":1},"outcome":"failed","error":error},
      {"type":"assistant","id":"msg_failed","time":{"created":2},"agent":"build","model":{"id":"m","providerID":"p"},"content":[],"error":error},
      {"type":"compaction","id":"msg_compact","time":{"created":3},"status":"failed","reason":"auto","error":error}],
      "cursor":{"previous":null,"next":null}});
    fs::write(rig.root.join("mode-page"), page.to_string()).unwrap();
    let view = rig.view().await;
    let (status, receipt) = rig.inbox_action(&view, "act_e2_hist", "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(rig.writes(), 1);
    assert_eq!(receipt["reasonCode"], "inbox_cancelled", "{receipt}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f1_credible_delivery_only() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    let id = "act_e2_f1_delivery";
    let bad = rig.root.join("bad-readback");
    fs::write(&bad, "denied-with-data").unwrap();
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed", "{receipt}");
    for mode in ["wrong-sid", "wrong-row"] {
        fs::write(&bad, mode).unwrap();
        let verify = rig.e2_verify(id).await;
        assert_eq!(verify["state"], "unconfirmed", "{mode} {verify}");
    }
    fs::write(&bad, "partial-delivery").unwrap();
    assert_eq!(
        rig.e2_verify(id).await["reasonCode"],
        "delivered_before_retract"
    );
    assert_eq!(rig.writes(), 1);
}

async fn e2_f1_rollback(mode: &str, expected: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    let id = "act_e2_f1_verify";
    let fault = rig.root.join(if mode == "log-moved" {
        "log-moved"
    } else {
        "bad-readback"
    });
    fs::write(&fault, mode).unwrap();
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{mode} {receipt}");
    assert_eq!(receipt["state"], "unconfirmed", "{mode} {receipt}");
    assert_eq!(rig.e2_verify(id).await["state"], "unconfirmed");
    fs::remove_file(fault).unwrap();
    let verify = rig.e2_verify(id).await;
    assert_eq!(verify["state"], expected, "{mode} {verify}");
    if expected == "settled" {
        assert_eq!(verify["reasonCode"], "inbox_cancelled");
    }
    assert_eq!(rig.writes(), 1);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f1_rollback_does_not_restore_cancel() {
    e2_f1_rollback("log-moved", "unconfirmed").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f1_item_present_despite_message_error() {
    e2_f1_rollback("conflicting-pair", "unconfirmed").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f1_failed_second_inbox_read_is_recoverable() {
    e2_f1_rollback("late-inbox-error", "settled").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f1_missing_ref_does_not_probe_optional_endpoints() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    fs::remove_file(rig.root.join("receipt-enabled")).unwrap();
    let path = rig.root.join("contract");
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc["components"]["schemas"]
        .as_object_mut()
        .unwrap()
        .remove("Event.Seq")
        .unwrap();
    fs::write(path, doc.to_string()).unwrap();
    let view = rig.view().await;
    let (status, receipt) = rig
        .inbox_action(&view, "act_e2_optional", "retract", &[])
        .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(rig.writes(), 1);
    assert!(!rig.root.join("watch-open").exists() && !rig.root.join("before-log").exists());
    assert_eq!(receipt["state"], "unconfirmed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f1_late_verifier_cannot_revive_conflicting_proof() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    let id = "act_e2_f1_race";
    fs::write(rig.root.join("bad-readback"), "inbox-error").unwrap();
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed");
    fs::remove_file(rig.root.join("bad-readback")).unwrap();
    let _ = fs::remove_file(rig.root.join("after-log"));
    fs::write(rig.root.join("hold-next-final-info"), "").unwrap();
    let race = async {
        until(|| rig.root.join("e2-info-paused").exists()).await;
        fs::write(rig.root.join("log-moved"), "").unwrap();
        let result = rig.e2_verify(id).await;
        fs::write(rig.root.join("resume-e2-info"), "").unwrap();
        result
    };
    let (late, conflict) = tokio::join!(rig.e2_verify(id), race);
    assert_eq!(conflict["state"], "unconfirmed", "{conflict}");
    assert_eq!(late["state"], "unconfirmed", "{late}");
    assert_eq!(rig.writes(), 1);
}

async fn e2_f2_later_page(mode: &str, on_verify: bool, expected: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    let id = "act_e2_f2_page";
    let fault = rig.root.join("bad-readback");
    fs::write(&fault, if on_verify { "message-error" } else { mode }).unwrap();
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{mode} {receipt}");
    let checked = if on_verify {
        assert_eq!(receipt["state"], "unconfirmed");
        fs::write(&fault, mode).unwrap();
        rig.e2_verify(id).await
    } else {
        receipt
    };
    assert!(rig.root.join("reached-bad-page").exists());
    assert_eq!(rig.writes(), 1);
    if mode == "later-page-unauthorized" {
        assert_eq!(checked["state"], "unconfirmed", "{checked}");
        return;
    }
    fs::remove_file(fault).unwrap();
    let again = rig.e2_verify(id).await;
    assert_eq!(again["state"], expected, "{mode} {checked} {again}");
    if expected == "settled" {
        assert_eq!(
            again["reasonCode"], "delivered_before_retract",
            "{mode} {checked} {again}"
        );
        assert_eq!(
            checked["reasonCode"], "delivered_before_retract",
            "{mode} {checked}"
        );
    }
    assert_eq!(rig.writes(), 1);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f2_missing_later_page_data_preserves_delivery() {
    e2_f2_later_page("later-page-missing", false, "settled").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f2_malformed_later_page_preserves_verify_delivery() {
    e2_f2_later_page("later-page-object", true, "settled").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f2_previous_conflict_survives_later_protocol_error() {
    e2_f2_later_page("later-page-conflict", true, "unconfirmed").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f2_unauthorized_still_invalidates_source() {
    e2_f2_later_page("later-page-unauthorized", false, "unconfirmed").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f2_invalid_first_page_cannot_prove_delivery() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.e2_setup("current");
    let view = rig.view().await;
    let id = "act_e2_f2_invalid";
    fs::write(rig.root.join("bad-readback"), "later-page-no-proof").unwrap();
    let (status, receipt) = rig.inbox_action(&view, id, "retract", &[]).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed");
    assert_eq!(rig.e2_verify(id).await["state"], "unconfirmed");
    assert!(rig.root.join("reached-bad-page").exists());
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_inbox_e2_f2_parameter_restrictions_skip_only_observation() {
    let _guard = opencode_observation::window_scope_test_lock();
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    for (i, mode) in ["pattern", "const", "path", "annotation"]
        .into_iter()
        .enumerate()
    {
        let rig = Rig::setup(false).await;
        rig.e2_setup("current");
        let allowed = mode == "annotation";
        if !allowed {
            fs::remove_file(rig.root.join("receipt-enabled")).unwrap();
        }
        let path = rig.root.join("contract");
        let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let params =
            &mut doc["paths"]["/api/experimental/session/{sessionID}/log"]["get"]["parameters"];
        match mode {
            "pattern" => params[2]["schema"]["pattern"] = json!("^true$"),
            "const" => params[2]["schema"]["const"] = json!("true"),
            "path" => doc["components"]["schemas"]["Session.ID"]["enum"] = json!(["ses_elsewhere"]),
            _ => {
                params[2]["schema"]["allOf"] = json!([{"description":"supported"}]);
                params[0]["schema"]["title"] = json!("Session");
                doc["components"]["schemas"]["Session.ID"]["description"] = json!("session");
            }
        }
        fs::write(path, doc.to_string()).unwrap();
        let view = rig.view().await;
        let (status, receipt) = rig
            .inbox_action(&view, &format!("act_e2_f2_contract_{i}"), "retract", &[])
            .await;
        assert_eq!(status, 200, "{mode} {receipt}");
        assert_eq!(rig.writes(), 1);
        assert_eq!(rig.root.join("watch-open").exists(), allowed, "{mode}");
        assert_eq!(rig.root.join("before-log").exists(), allowed, "{mode}");
        assert_eq!(
            receipt["state"],
            if allowed { "settled" } else { "unconfirmed" },
            "{mode} {receipt}"
        );
        rig.hub.stop_bridge().await;
    }
}

async fn fix1_rig() -> Option<Rig> {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        None
    } else {
        Some(Rig::setup(false).await)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_fix1_reserved_contract() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let view = rig.view().await;
    let lock = rig
        .hub
        .outbox_runtime()
        .session_lock(SID)
        .lock_owned()
        .await;
    let posted = rig.send(&view, "act_r3_reserved");
    until(||rig.hub.store().with(|c|c.query_row("SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE action_id='act_r3_reserved' AND state='not_sent')",[],|r|r.get::<_,bool>(0)).unwrap())).await;
    let mut doc = operation_contract();
    doc["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/api/session/{sessionID}/form")
        .unwrap();
    fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
    drop(lock);
    let (_, reply) = posted.await.unwrap();
    assert_eq!(rig.writes(), 0, "{reply}");
}

async fn fix1_seal(rig: &Rig, busy: bool) {
    let view = rig.view().await;
    fs::write(rig.root.join("hold"), "").unwrap();
    let posted = rig.send(&view, "act_r3_sealed");
    until(|| rig.root.join("entered").exists()).await;
    if busy {
        fs::write(rig.root.join("busy"), "100").unwrap();
    } else {
        fs::write(rig.root.join("pending"), "").unwrap();
    }
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (_, reply) = posted.await.unwrap();
    assert_eq!(rig.writes(), 0, "{reply}");
    if busy {
        assert_eq!(reply["state"], "queued", "{reply}");
        let previous: Option<String> = rig
            .hub
            .store()
            .with(|c| {
                c.query_row(
                    "SELECT previous_turn_id FROM opencode_outbox WHERE action_id='act_r3_sealed'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(previous.as_deref(), Some("busy:100"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_fix1_sealed_pending() {
    let _guard = opencode_observation::window_scope_test_lock();
    if let Some(rig) = fix1_rig().await {
        fix1_seal(&rig, false).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_fix1_sealed_busy() {
    let _guard = opencode_observation::window_scope_test_lock();
    if let Some(rig) = fix1_rig().await {
        fix1_seal(&rig, true).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_fix1_restored_message() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let mut doc = operation_contract();
    doc["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/api/session/{sessionID}/message")
        .unwrap();
    fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
    assert_eq!(
        rig.view().await["operationDecisions"]["send"]["allowed"],
        false
    );
    fs::remove_file(rig.root.join("contract")).unwrap();
    let view = rig.view().await;
    assert_eq!(view["operationDecisions"]["send"]["allowed"], true);
    let (_, reply) = rig.send(&view, "act_r3_restored").await.unwrap();
    assert_eq!(rig.writes(), 1, "{reply}");
    assert_eq!(reply["state"], "confirmed", "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_fix1_upload_old_revision() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.hub
        .store()
        .with(|conn| crate::database::dao::opencode_upload_objects::purge_expired(conn, 0))
        .unwrap();
    let view = rig.view().await;
    let mut doc = operation_contract();
    doc["info"]["description"] = json!("changed");
    fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
    let (status, body) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "old.txt",
        b"fixture",
        view["bindingToken"].as_str().unwrap(),
        view["capabilityRevision"].as_str().unwrap(),
    )
    .await;
    assert!(!status.is_success(), "{body}");
    assert!(!rig.root.join("project/.tuvis-attachments").exists());
    assert_eq!(
        rig.hub.store().with(|c| c
            .query_row("SELECT count(*) FROM opencode_upload_objects", [], |r| r
                .get::<_, i64>(0))
            .unwrap()),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_fix1_agent_candidates() {
    let _guard = opencode_observation::window_scope_test_lock();
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    for fault in [
        "undeclared-agent",
        "required-agent",
        "foreign",
        "hidden-missing",
        "no-agent",
        "null-agent",
        "healthy",
    ] {
        let rig = Rig::setup(false).await;
        fs::write(rig.root.join(fault), "").unwrap();
        if matches!(fault, "undeclared-agent" | "required-agent") {
            let mut doc = operation_contract();
            let info = &mut doc["components"]["schemas"]["Session.Info"];
            if fault == "undeclared-agent" {
                info["properties"]
                    .as_object_mut()
                    .unwrap()
                    .remove("agent")
                    .unwrap();
            } else {
                info["required"] = json!(["id", "agent"]);
            }
            fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
        }
        if fault == "no-agent" {
            let mut doc = operation_contract();
            doc["paths"]
                .as_object_mut()
                .unwrap()
                .remove("/api/agent")
                .unwrap();
            fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
        }
        let view = rig.view().await;
        let (read, agents) = get_json_with_binding(
            &rig.app,
            &format!(
                "/m/api/v1/opencode/agents?session_id={SID}&windowIdentity={}",
                rig.id
            ),
            view["bindingToken"].as_str().unwrap(),
        )
        .await;
        assert_eq!(read.is_success(), fault == "healthy", "{fault}: {agents}");
        let body = json!({"actionId":"act_r3_mode","sessionId":SID,"bindingToken":view["bindingToken"],"operation":{"kind":"set_agent","agent":"plan"}});
        let (_, reply) = post_action(
            &rig.app,
            Some(&rig.id),
            body,
            view["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await;
        assert_eq!(
            rig.writes(),
            usize::from(fault == "healthy"),
            "{fault}: {reply}"
        );
        if fault == "healthy" {
            assert_eq!(view["runtimeState"], "idle");
            assert_eq!(agents["unspecified"], true, "{agents}");
            assert_eq!(reply["state"], "settled", "{reply}");
            assert_eq!(reply["reasonCode"], "agent_configured", "{reply}");
        }
        if fault == "no-agent" {
            assert_eq!(view["operationDecisions"]["set_agent"]["allowed"], false);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_fix1_stop_missing_time() {
    let _guard = opencode_observation::window_scope_test_lock();
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    for bad in [
        json!({}),
        json!({"idle":50}),
        json!({"busy":200,"idle":201}),
    ] {
        let rig = Rig::setup(false).await;
        fs::write(rig.root.join("busy"), "100").unwrap();
        fs::write(
            rig.root.join("sent"),
            json!({"id":"msg_original","type":"user","text":"fixture","time":{"created":100}})
                .to_string(),
        )
        .unwrap();
        fs::write(rig.root.join("bad-time"), bad.to_string()).unwrap();
        if bad.get("busy").is_some() {
            fs::write(rig.root.join("negative"), "").unwrap();
        }
        let view = rig.view().await;
        let body = json!({"actionId":"act_r3_stop_bad","sessionId":SID,"bindingToken":view["bindingToken"],"operation":{"kind":"stop_session"}});
        let (_, reply) = post_action(
            &rig.app,
            Some(&rig.id),
            body,
            view["capabilityRevision"].as_str(),
            view["objectRevision"].as_str(),
            None,
        )
        .await;
        assert_eq!(rig.writes(), 1, "{reply}");
        assert_eq!(reply["state"], "unconfirmed", "{bad}: {reply}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_fix1_stop_without_messages() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let mut doc = operation_contract();
    doc["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/api/session/{sessionID}/message")
        .unwrap();
    fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
    fs::write(rig.root.join("busy"), "100").unwrap();
    let view = rig.view().await;
    assert_eq!(view["runtimeState"], "running");
    assert!(view["objectRevision"].is_string());
    let body = json!({"actionId":"act_r3_stop_only","sessionId":SID,"bindingToken":view["bindingToken"],"operation":{"kind":"stop_session"}});
    let (_, reply) = post_action(
        &rig.app,
        Some(&rig.id),
        body,
        view["capabilityRevision"].as_str(),
        view["objectRevision"].as_str(),
        None,
    )
    .await;
    assert_eq!(rig.writes(), 1, "{reply}");
    assert_eq!(reply["state"], "settled", "{reply}");
}

async fn fix2_mode_seal(rig: &Rig, scenario: &str) {
    let view = rig.view().await;
    assert_eq!(view["operationDecisions"]["set_agent"]["allowed"], true);
    let body = json!({"actionId":"act_r3_mode_seal","sessionId":SID,"bindingToken":view["bindingToken"],"operation":{"kind":"set_agent","agent":"plan"}});
    let app = rig.app.clone();
    let id = rig.id.clone();
    fs::write(rig.root.join("hold"), "").unwrap();
    let posted = tokio::spawn(async move {
        post_action(
            &app,
            Some(&id),
            body,
            view["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await
    });
    until(|| rig.root.join("entered").exists() || posted.is_finished()).await;
    assert!(
        rig.root.join("entered").exists(),
        "must reach sealed connection"
    );
    let should_post = !matches!(scenario, "busy" | "unknown");
    match scenario {
        "busy" => fs::write(rig.root.join("busy"), "100").unwrap(),
        "unknown" => fs::write(rig.root.join("unknown-activity"), "").unwrap(),
        "idle" => {}
        _ => {
            // 计划之后、POST 之前，桌面已经完成一轮。截断页和错父项也不能给本动作签实效。
            let user = json!({"id":"u","type":"user","time":{"created":2},"text":"desktop"});
            let assistant = json!({"id":"a","type":"assistant","parentID":if scenario=="foreign" {"other"} else {"u"},"time":{"created":3},"agent":"plan","text":"result"});
            let page = json!({"data":[assistant,user],"cursor":{"previous":if scenario=="truncated"{json!("older")}else{Value::Null},"next":null}});
            fs::write(rig.root.join("mode-page"), page.to_string()).unwrap();
        }
    }
    if should_post && scenario != "foreign" {
        // 仅在写入后才有正式配置回读。写前仍是明确空闲。
        fs::write(rig.root.join("confirm-mode"), "").unwrap();
    }
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (status, reply) = posted.await.unwrap();
    assert_eq!(
        rig.writes(),
        usize::from(should_post),
        "{scenario}: {reply}"
    );
    if should_post {
        assert_eq!(status, 200, "{reply}");
        if scenario == "foreign" {
            assert_eq!(reply["state"], "unconfirmed", "{reply}");
        } else {
            assert_eq!(reply["state"], "settled", "{reply}");
            assert_eq!(
                reply["reasonCode"], "agent_configured",
                "{scenario}: {reply}"
            );
        }
    } else {
        assert!(!rig.root.join("payload").exists());
        assert_ne!(reply["state"], "settled", "{reply}");
    }
}

macro_rules! mode_seal_test {
    ($name:ident, $scenario:literal) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            let _guard = opencode_observation::window_scope_test_lock();
            if let Some(rig) = fix1_rig().await {
                fix2_mode_seal(&rig, $scenario).await;
            }
        }
    };
}
mode_seal_test!(r3_operation_evidence_fix2_busy, "busy");
mode_seal_test!(r3_operation_evidence_fix2_unknown, "unknown");
mode_seal_test!(r3_operation_evidence_fix2_idle, "idle");
mode_seal_test!(r3_operation_evidence_fix2_foreign_parent, "foreign");
mode_seal_test!(r3_operation_evidence_fix2_truncated_page, "truncated");
mode_seal_test!(r3_operation_evidence_fix2_desktop_before_write, "desktop");

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_decision_without_event() {
    pending_result_case("form", "missing", "acknowledged").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_answer_conflict() {
    pending_result_case("permission", "mismatch", "unconfirmed").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_decision_results() {
    for mode in ["reject", "after", "always"] {
        pending_result_case("form", mode, "confirmed").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_decision_false_positives() {
    for mode in [
        "opposite",
        "foreign",
        "session",
        "replay",
        "disconnect",
        "old",
        "partial",
        "project",
        "action",
    ] {
        pending_result_case("form", mode, "unconfirmed").await;
    }
    pending_result_case("form", "request", "acknowledged").await;
    pending_result_case("form", "early", "refused").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_answer_results() {
    pending_result_case("permission", "exact", "confirmed").await;
    for mode in [
        "changed",
        "wrong_id",
        "wrong_sid",
        "extra",
        "missing_answer",
        "missing_field",
    ] {
        pending_result_case("permission", mode, "unconfirmed").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_operation_evidence_physical_decision_lost_and_changed_scope() {
    pending_result_case("form", "lost", "unconfirmed").await;
    pending_result_case("permission", "lost", "unconfirmed").await;
    pending_result_case("form", "scope_changed", "refused").await;
}

macro_rules! receipt_fix_case {
    ($name:ident,$missing:literal,$mode:literal,$expected:literal) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            pending_result_case($missing, $mode, $expected).await;
        }
    };
}
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_seal_save,
    "form",
    "seal_save",
    "refused"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_asked,
    "form",
    "asked",
    "refused"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_global_bad,
    "form",
    "global_bad",
    "refused"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_seal_form,
    "permission",
    "seal_form",
    "refused"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_seal_cancel,
    "permission",
    "seal_cancel",
    "refused"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_global,
    "form",
    "global",
    "confirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_unrelated,
    "form",
    "unrelated",
    "confirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_preclose,
    "form",
    "preclose",
    "acknowledged"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_half,
    "form",
    "half",
    "acknowledged"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_over,
    "form",
    "over",
    "acknowledged"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_late_conflict,
    "form",
    "late_conflict",
    "unconfirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_late_replay,
    "form",
    "late_replay",
    "unconfirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_late_close,
    "form",
    "late_close",
    "unconfirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_broader,
    "form",
    "broader",
    "unconfirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_saved_before_failed,
    "form",
    "saved_before_failed",
    "unconfirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_cancel_same,
    "permission",
    "cancel_same",
    "unconfirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_cancel_other,
    "permission",
    "cancel_other",
    "unconfirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_cancel_legacy,
    "permission",
    "cancel_legacy",
    "unconfirmed"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_deadline,
    "form",
    "deadline",
    "acknowledged"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_invalid,
    "form",
    "invalid",
    "acknowledged"
);
receipt_fix_case!(
    r3_operation_evidence_t8c_f1_pre_other,
    "form",
    "pre_other",
    "confirmed"
);
async fn pending_result_case(missing: &str, mode: &str, expected: &str) {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    {
        let rig = Rig::setup(false).await;
        let mut contract = operation_contract();
        assert!(contract["paths"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("/api/session/{{sessionID}}/{missing}"))
            .is_some());
        fs::write(rig.root.join("contract"), contract.to_string()).unwrap();
        fs::write(rig.root.join("resolved"), mode).unwrap();
        fs::write(rig.root.join("pending"), "").unwrap();
        let view = rig.view().await;
        let form = missing == "permission";
        let (unavailable, available, op, id) = if form {
            (
                "permissionsUnavailable",
                "formsUnavailable",
                "answer_group",
                "frm-scope",
            )
        } else {
            (
                "formsUnavailable",
                "permissionsUnavailable",
                "permission_once",
                "perm-scope",
            )
        };
        assert_eq!(view[unavailable], codes::OC_CONTRACT_MISSING);
        assert!(view[available].is_null(), "{view}");
        assert_eq!(view["operationDecisions"][op]["allowed"], true, "{view}");
        let item = &view["pending"][0];
        assert_eq!(item["id"], id, "{view}");
        let decision = match mode {
            "reject" => "reject",
            "always"
            | "old"
            | "partial"
            | "scope_changed"
            | "project"
            | "action"
            | "broader"
            | "unrelated"
            | "saved_before_failed"
            | "seal_save" => "always",
            _ => "once",
        };
        if mode == "scope_changed" {
            fs::write(rig.root.join("scope-changed"), "").unwrap();
        }
        let mut operation = if form {
            json!({"kind":"answer","formId":id,"contextToken":item["context_token"],"answers":{"q":{"kind":"text","value":"red"}}})
        } else {
            json!({"kind":"decide","requestId":id,"contextToken":item["context_token"],"decision":decision})
        };
        if matches!(mode, "exact" | "missing_field") {
            operation["answers"]["tags"] = json!({"kind":"multi","value":["a","b"]});
        }
        let body = json!({"actionId":"act_r3_partial_pending","sessionId":SID,"bindingToken":view["bindingToken"],"operation":operation});
        let submit = post_action(
            &rig.app,
            Some(&rig.id),
            body.clone(),
            view["capabilityRevision"].as_str(),
            item["objectRevision"].as_str(),
            None,
        );
        let (status, receipt) = if mode.starts_with("seal_") || mode == "global_bad" {
            fs::write(rig.root.join("hold"), "").unwrap();
            let change = async {
                until(|| rig.root.join("entered").exists()).await;
                fs::write(rig.root.join("seal-changed"), "").unwrap();
                if mode == "seal_save" {
                    fs::write(rig.root.join("scope-changed"), "").unwrap();
                }
                fs::remove_file(rig.root.join("hold")).unwrap();
            };
            tokio::join!(submit, change).0
        } else {
            submit.await
        };
        if expected == "refused" {
            assert_eq!(status, StatusCode::CONFLICT, "{mode} {status} {receipt}");
            assert_eq!(rig.writes(), 0);
            let stale:bool=rig.hub.store().with(|c|c.query_row("SELECT EXISTS(SELECT 1 FROM opencode_native_claims WHERE action_id='act_r3_partial_pending')",[],|r|r.get(0)).unwrap());
            assert!(!stale, "{mode}: 原请求不得遗留未决占用");
            rig.hub.stop_bridge().await;
            return;
        }
        assert_eq!(status, StatusCode::OK, "{receipt}");
        if matches!(
            mode,
            "lost" | "missing" | "changed" | "half" | "invalid" | "over" | "preclose"
        ) || mode.starts_with("cancel_")
        {
            if mode == "cancel_legacy" {
                rig.hub.store().with(|c|c.execute("UPDATE opencode_native_actions SET answer_context_sha256=NULL WHERE action_id='act_r3_partial_pending'",[])).unwrap();
            }
            let (replay_status, replay) = post_action(
                &rig.app,
                Some(&rig.id),
                body,
                view["capabilityRevision"].as_str(),
                item["objectRevision"].as_str(),
                None,
            )
            .await;
            assert_eq!(replay_status, StatusCode::OK, "{replay}");
            assert_eq!(replay["state"], expected, "{replay}");
            let response = rig
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/m/api/v1/opencode/actions/act_r3_partial_pending/verify")
                        .header("cookie", COOKIE)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let verified: Value = serde_json::from_str(&body_str(response).await).unwrap();
            assert_eq!(
                verified["state"],
                if form && matches!(mode, "lost" | "cancel_same") {
                    "settled"
                } else {
                    expected
                },
                "{verified}"
            );
            assert!(verified["nativeId"].is_null());
        }
        assert_eq!(rig.writes(), 1, "{mode}: {receipt}");
        assert_eq!(receipt["state"], expected, "{mode}: {receipt}");
        if expected == "confirmed" {
            assert_eq!(receipt["nativeId"], id, "{receipt}");
        }
        if expected != "confirmed" {
            assert!(receipt["nativeId"].is_null(), "{receipt}");
        }
        rig.hub.stop_bridge().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_aba_before_click() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let first = rig.view().await;
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    assert_eq!(
        first["capabilityRevision"],
        rig.view().await["capabilityRevision"]
    );
    rig.overlap().await;
    *rig.b.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let (_, body) = rig.send(&first, "act_shared_old").await.unwrap();
    assert_eq!(rig.writes(), 0, "{body}");
    let (status, reply) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "stale.txt",
        b"fixture",
        first["bindingToken"].as_str().unwrap(),
        first["capabilityRevision"].as_str().unwrap(),
    )
    .await;
    assert!(!status.is_success(), "{reply}");
    assert!(!rig.root.join("project/.tuvis-attachments").exists());
    let next = rig.view().await;
    assert_ne!(first["capabilityRevision"], next["capabilityRevision"]);
    assert_eq!(first["bindingToken"], next["bindingToken"]);
    assert_eq!(next["operationDecisions"]["send"]["allowed"], true);
    let (_, body) = rig.send(&next, "act_shared_new").await.unwrap();
    assert_eq!(rig.writes(), 1, "{body}");
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_full_membership() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(false).await;
    let single = rig.view().await;
    rig.overlap().await;
    let shared = rig.view().await;
    assert_eq!(shared["admissionEvidence"]["sharedSession"], true);
    assert_ne!(single["capabilityRevision"], shared["capabilityRevision"]);
    assert_eq!(
        rig.hub
            .verified_members_for_tests(shared["bindingToken"].as_str().unwrap()),
        Some(2)
    );
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    assert_eq!(
        shared["capabilityRevision"],
        rig.view().await["capabilityRevision"]
    );
    let desc: Value =
        serde_json::from_slice(&fs::read(rig.root.join("service.json")).unwrap()).unwrap();
    let port = reqwest::Url::parse(desc["url"].as_str().unwrap())
        .unwrap()
        .port()
        .unwrap();
    rig.b.close();
    let _third = Window::new(&rig.root, port, SID).await;
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let changed = rig.view().await;
    assert_eq!(changed["admissionEvidence"]["sharedSession"], true);
    assert_ne!(shared["capabilityRevision"], changed["capabilityRevision"]);
    assert_eq!(
        rig.hub
            .verified_members_for_tests(changed["bindingToken"].as_str().unwrap()),
        Some(2)
    );
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _foreign = Window::new(&rig.root, other.local_addr().unwrap().port(), SID).await;
    let _held = other.accept().await.unwrap();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let mixed = rig.view().await;
    assert_eq!(mixed["routeReasonCode"], "OC_WINDOW_SCOPE_SHARED");
    assert_eq!(
        rig.hub
            .verified_members_for_tests(mixed["bindingToken"].as_str().unwrap()),
        None
    );
    assert_eq!(rig.writes(), 0);
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_selected_leaves_and_returns() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let first = rig.view().await;
    *rig.a.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    assert!(rig
        .hub
        .windows_opened_sessions_checked(SID)
        .unwrap()
        .is_empty());
    *rig.a.sid.lock().unwrap() = SID.into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let next = rig.view().await;
    assert_ne!(first["capabilityRevision"], next["capabilityRevision"]);
    let (_, body) = rig.send(&first, "act_shared_return").await.unwrap();
    assert_eq!(rig.writes(), 0, "{body}");
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_after_claim_aba() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(true).await;
    let first = rig.view().await;
    let posted = rig.send(&first, "act_shared_aba_claim");
    tokio::time::timeout(Duration::from_secs(12), rig.hold.started.notified())
        .await
        .unwrap();
    rig.overlap().await;
    *rig.b.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    rig.hold.release.store(true, Ordering::SeqCst);
    let (_, body) = posted.await.unwrap();
    assert_eq!(rig.writes(), 0, "{body}");
    assert_eq!(body["state"], "unconfirmed", "{body}");
    rig.hub.stop_bridge().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_queue_aba() {
    check_queue_aba(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix1_queue_live_slot() {
    check_queue_aba(false).await;
}

async fn check_queue_aba(refresh: bool) {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup(false).await;
    let mut doc = operation_contract();
    doc["components"]["schemas"]["Session.Inbox.Delivery"]["enum"] = json!(["queue"]);
    doc["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]["delivery"]["enum"] = json!(["queue"]);
    fs::write(rig.root.join("contract"), doc.to_string()).unwrap();
    fs::write(rig.root.join("busy"), "100").unwrap();
    fs::write(
        rig.root.join("sent"),
        json!({"id":"msg_original","type":"user","text":"busy","time":{"created":100}}).to_string(),
    )
    .unwrap();
    let view = rig.view().await;
    assert_eq!(view["operationDecisions"]["send"]["allowed"], true);
    assert_eq!(view["operationDecisions"]["steer"]["allowed"], false);
    // 让手动 flush 确定拿到首个判定。否则后台可能先写入永久拒绝原因，
    // 随后的手动 flush 会按设计直接返回 Ok，无法断言首次拒绝的错误码。
    let worker = Arc::new(super::super::outbox::WorkerCallbackHold::new());
    super::super::outbox::arm_worker_callback_hold_for_tests(worker.clone());
    let (status, receipt) = rig.send(&view, "act_r3_scope_queue").await.unwrap();
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "queued", "{receipt}");
    assert_eq!(rig.writes(), 0);
    tokio::time::timeout(Duration::from_secs(8), worker.reached.notified())
        .await
        .expect("本轮后台已取得该队首并停在回调前");
    rig.overlap().await;
    *rig.b.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    if refresh {
        let fresh = rig.view().await;
        assert_eq!(fresh["operationDecisions"]["send"]["allowed"], true);
    }
    let stored:(i64,String,String)=rig.hub.store().with(|conn|conn.query_row(
        "SELECT window_scope_version,window_scope_revision,windows_send_binding FROM opencode_native_actions WHERE action_id='act_r3_scope_queue'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap());
    assert_eq!(stored.0, 1);
    assert!(stored.1.starts_with("ws1-"));
    assert!(!stored.2.contains(&stored.1));
    fs::write(rig.root.join("idle"), "").unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    // 后台 1 Hz worker 可能已登记 Active 队首退避。直接调用它使用的同一逐窗回调，
    // 避免手动 tick 只跳过本轮扫描，仍完整执行原队列冻结校验和派发逻辑。
    let (scope, _) = rig
        .hub
        .store()
        .with(|conn| {
            crate::database::dao::opencode_outbox::windows_action_scope(conn, "act_r3_scope_queue")
        })
        .unwrap()
        .unwrap();
    let epoch = rig.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
    let err = rig
        .hub
        .flush_outbox_scoped(&session, epoch, Some(&scope))
        .await
        .unwrap_err();
    worker.release.notify_one();
    assert!(
        rig.hub
            .cached_windows_context_for_binding(SID, view["bindingToken"].as_str().unwrap())
            .is_some(),
        "旧队首不得改写已发布的绑定"
    );
    assert!(
        rig.hub.windows_outbox_worker_scopes().unwrap().is_empty(),
        "失效队首不能再周期唤醒：{err:?}"
    );
    assert_eq!(err.code, codes::OC_ROUTE_WINDOW_MISMATCH, "{err:?}");
    let reason: String = rig.hub.store().with(|conn| {
        conn.query_row(
            "SELECT reason_code FROM opencode_native_actions WHERE action_id='act_r3_scope_queue'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert!(super::super::actions::permanently_blocked_queued_reason(
        Some(&reason)
    ));
    assert_eq!(rig.writes(), 0);
    let state: String = rig.hub.store().with(|conn| {
        conn.query_row(
            "SELECT state FROM opencode_native_actions WHERE action_id='act_r3_scope_queue'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(state, "queued");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_late_confirmation_cannot_publish_old_members() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let app = rig.app.clone();
    let uri = format!(
        "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
        rig.id
    );
    fs::write(rig.root.join("hold-confirm"), "").unwrap();
    let pending = tokio::spawn(async move { get_json(&app, &uri).await });
    until(|| rig.root.join("confirm-entered").exists() || pending.is_finished()).await;
    assert!(rig.root.join("confirm-entered").exists());
    rig.overlap().await;
    *rig.b.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    fs::remove_file(rig.root.join("hold-confirm")).unwrap();
    let (status, body) = pending.await.unwrap();
    assert_eq!(status, 503, "{body}");
    assert_ne!(body["operationDecisions"]["send"]["allowed"], true);
    let fresh = rig.view().await;
    assert_eq!(fresh["operationDecisions"]["send"]["allowed"], true);
    assert_eq!(rig.writes(), 0);
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_upload_aba_while_copying() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let first = rig.view().await;
    let sid = rig.b.sid.clone();
    let root = rig.root.clone();
    let runtime = tokio::runtime::Handle::current();
    let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = changes.clone();
    let _probe = crate::remote::attachments::publish_probe::watch(
        &rig.root.join("project"),
        Arc::new(move |published| {
            assert!(!published);
            runtime.block_on(async {
                *sid.lock().unwrap() = SID.into();
                opencode_observation::collect_once_in_for_tests(&root).await;
                *sid.lock().unwrap() = "ses_other".into();
                opencode_observation::collect_once_in_for_tests(&root).await;
            });
            count.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let (status, body) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "late.txt",
        b"fixture",
        first["bindingToken"].as_str().unwrap(),
        first["capabilityRevision"].as_str().unwrap(),
    )
    .await;
    assert_eq!(changes.load(Ordering::SeqCst), 1);
    assert_eq!(status, 409, "{body}");
    assert!(!rig
        .root
        .join("project/.tuvis-attachments/ses_r3_scope/late.txt")
        .exists());
    assert_eq!(
        rig.hub.store().with(|conn| conn
            .query_row("SELECT COUNT(*) FROM opencode_upload_objects", [], |r| r
                .get::<_, i64>(0))
            .unwrap()),
        0
    );
    assert_eq!(rig.writes(), 0);
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_sse_publishes_only_membership_changes() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let original = rig.view().await;
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    rig.overlap().await;
    *rig.b.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    // SSE 刚连上时补读，消息、能力、绑定和成员数量都与原 GET 相同。
    let (mut rx, _pin) = rig
        .hub
        .windows_readonly_watch(&session, original["bindingToken"].as_str().unwrap())
        .unwrap();
    tokio::time::timeout(Duration::from_secs(9), rx.changed())
        .await
        .expect("成员修订变化必须单独通知订阅者")
        .unwrap();
    let changed = *rx.borrow_and_update();
    assert_eq!(changed, original["revision"].as_u64().unwrap() + 1);
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let next = rig.view().await;
    assert_eq!(next["revision"].as_u64(), Some(changed));
    assert_ne!(next["capabilityRevision"], original["capabilityRevision"]);
    assert_eq!(next["bindingToken"], original["bindingToken"]);
    assert!(!rx.has_changed().unwrap());
    assert_eq!(rig.writes(), 0);
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix1_peer_aba() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    rig.overlap().await;
    let first = rig.view().await;
    let token = first["bindingToken"].as_str().unwrap();
    assert_eq!(rig.hub.verified_members_for_tests(token), Some(2));
    let alternate = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    rig.b
        .reconnect(&rig.root, alternate.local_addr().unwrap().port())
        .await;
    let _stream = alternate.accept().await.unwrap();
    let failed = rig.view().await;
    assert_eq!(rig.hub.verified_members_for_tests(token), None);
    assert_ne!(first["capabilityRevision"], failed["capabilityRevision"]);
    let desc: Value =
        serde_json::from_slice(&fs::read(rig.root.join("service.json")).unwrap()).unwrap();
    let port = reqwest::Url::parse(desc["url"].as_str().unwrap())
        .unwrap()
        .port()
        .unwrap();
    rig.b.reconnect(&rig.root, port).await;
    let restored = rig.view().await;
    assert_eq!(rig.hub.verified_members_for_tests(token), Some(2));
    assert_ne!(first["capabilityRevision"], restored["capabilityRevision"]);
    assert_eq!(
        restored["capabilityRevision"],
        rig.view().await["capabilityRevision"]
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix1_idle_subscription() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let view = rig.view().await;
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let (mut rx, _pin) = rig
        .hub
        .windows_readonly_watch(&session, view["bindingToken"].as_str().unwrap())
        .unwrap();
    until(|| rig.root.join("watch-read").exists()).await;
    // 逐窗读许可保证首次自动补读已经提交，此后回环服务只发送 SSE 注释。
    let stable = rig.view().await;
    assert_eq!(
        *rx.borrow_and_update(),
        stable["revision"].as_u64().unwrap()
    );
    rig.overlap().await;
    tokio::time::timeout(Duration::from_secs(8), rx.changed())
        .await
        .expect("既有订阅应获知兄弟窗加入")
        .unwrap();
    let joined = *rx.borrow_and_update();
    assert_eq!(joined, stable["revision"].as_u64().unwrap() + 1);
    fs::remove_file(rig.root.join("watch-read")).unwrap();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(2300), rx.changed())
            .await
            .is_err()
    );
    assert!(
        !rig.root.join("watch-read").exists(),
        "普通心跳不得触发上游补读"
    );
    *rig.b.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    tokio::time::timeout(Duration::from_secs(8), rx.changed())
        .await
        .expect("既有订阅应获知兄弟窗退出")
        .unwrap();
    assert_eq!(*rx.borrow_and_update(), joined + 1);
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix1_alias_upload() {
    check_alias(true).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix1_alias_first_send() {
    check_alias(false).await;
}
async fn check_alias(upload: bool) {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(false, true).await;
    let original = rig.view().await;
    assert_eq!(
        original["operationDecisions"]["send"]["allowed"], true,
        "{original}"
    );
    fs::write(rig.root.join("alias-swap"), "").unwrap();
    let (_, body) = rig
        .send(&original, "act_scope_wrong_location")
        .await
        .unwrap();
    assert_eq!(rig.writes(), 0, "{body}");
    fs::remove_file(rig.root.join("alias-swap")).unwrap();
    let next = rig.view().await;
    if upload {
        let (status, response) = upload_native_attachment(
            &rig.app,
            SID,
            Some(&rig.id),
            "file.txt",
            b"x",
            next["bindingToken"].as_str().unwrap(),
            next["capabilityRevision"].as_str().unwrap(),
        )
        .await;
        assert!(status.is_success(), "{response}");
    } else {
        let (_, body) = rig.send(&next, "act_scope_alias").await.unwrap();
        assert_eq!(rig.writes(), 1, "{body}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix1_project_aba() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let first = rig.view().await;
    fs::write(rig.root.join("different-project"), "").unwrap();
    let second = rig.view().await;
    assert_ne!(first["bindingToken"], second["bindingToken"]);
    fs::remove_file(rig.root.join("different-project")).unwrap();
    let third = rig.view().await;
    assert_eq!(first["bindingToken"], third["bindingToken"]);
    assert_ne!(first["capabilityRevision"], third["capabilityRevision"]);
    let (_, body) = rig.send(&first, "act_scope_old_project").await.unwrap();
    assert_eq!(rig.writes(), 0, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix1_cold_queue() {
    use crate::database::dao::{opencode_actions as actions, opencode_outbox as queue};
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("busy"), "100").unwrap();
    fs::write(
        rig.root.join("sent"),
        json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}}).to_string(),
    )
    .unwrap();
    let original = rig.view().await;
    let action = "act_cold_unchanged";
    let (_, body) = rig.send(&original, action).await.unwrap();
    assert_eq!(body["state"], "queued", "{body}");
    let (row, binding, command) = rig.hub.store().with(|conn| {
        conn.execute("UPDATE opencode_windows_queue_scopes SET paused=1", [])
            .unwrap();
        let send: super::super::outbox::FrozenSend =
            serde_json::from_str(&queue::frozen_json(conn, action).unwrap().unwrap()).unwrap();
        (
            actions::get_action_conn(conn, action).unwrap().unwrap(),
            actions::windows_send_binding_conn(conn, action)
                .unwrap()
                .unwrap(),
            send.command,
        )
    });
    rig.hub
        .evict_scope_source_for_tests(original["bindingToken"].as_str().unwrap());
    let snapshot = rig
        .hub
        .windows_queued_send_snapshot(&binding, &row, &command)
        .await
        .unwrap();
    let next = rig.view().await;
    assert_eq!(snapshot.binding_token, next["bindingToken"]);
    rig.hub
        .evict_scope_source_for_tests(&snapshot.binding_token);
    rig.overlap().await;
    *rig.b.sid.lock().unwrap() = "ses_other".into();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    fs::remove_file(rig.root.join("seen-contract")).unwrap();
    let error = rig
        .hub
        .windows_queued_send_snapshot(&binding, &row, &command)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, codes::OC_ROUTE_WINDOW_MISMATCH);
    assert!(
        !rig.root.join("seen-contract").exists(),
        "An invalidated queue head must not contact the upstream service"
    );
    assert_eq!(rig.writes(), 0);
}

impl Rig {
    async fn pinned(&self, token: &str) -> (StatusCode, Value) {
        get_json_with_binding(
            &self.app,
            &format!(
                "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
                self.id
            ),
            token,
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix2_pinned_project_and_untrusted_request() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap();
    let (status, _) = rig.pinned("invented-token").await;
    assert_eq!(status, 409);
    let (status, same) = rig.pinned(token).await;
    assert_eq!(status, 200);
    assert_eq!(same["capabilityRevision"], original["capabilityRevision"]);
    fs::write(rig.root.join("different-project"), "").unwrap();
    let (status, foreign) = rig.pinned(token).await;
    assert_eq!(status, 409, "{foreign}");
    assert!(foreign["messages"].is_null());
    fs::remove_file(rig.root.join("different-project")).unwrap();
    let restored = rig.view().await;
    assert_ne!(
        original["capabilityRevision"],
        restored["capabilityRevision"]
    );
    let (_, body) = rig.send(&original, "act_old_pinned").await.unwrap();
    assert_eq!(rig.writes(), 0, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix2_pinned_endpoint() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let original = rig.view().await;
    let alternate = fs::read_to_string(rig.root.join("alternate-port"))
        .unwrap()
        .parse()
        .unwrap();
    let desc: Value =
        serde_json::from_slice(&fs::read(rig.root.join("service.json")).unwrap()).unwrap();
    let port = reqwest::Url::parse(desc["url"].as_str().unwrap())
        .unwrap()
        .port()
        .unwrap();
    rig.a.reconnect(&rig.root, alternate).await;
    let (status, body) = rig.pinned(original["bindingToken"].as_str().unwrap()).await;
    assert_eq!(status, 409, "{body}");
    rig.a.reconnect(&rig.root, port).await;
    let restored = rig.view().await;
    assert_ne!(
        original["capabilityRevision"],
        restored["capabilityRevision"]
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix2_selected_leaves_during_bridge() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap();
    fs::write(rig.root.join("hold-confirm"), "").unwrap();
    let pending = rig.pinned(token);
    let switch = async {
        until(|| rig.root.join("confirm-entered").exists()).await;
        *rig.a.sid.lock().unwrap() = "ses_other".into();
        opencode_observation::collect_once_in_for_tests(&rig.root).await;
        fs::remove_file(rig.root.join("hold-confirm")).unwrap();
    };
    let ((status, body), ()) = tokio::join!(pending, switch);
    assert_eq!(status, 503, "{body}");
    assert!(body["messages"].is_null());
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix2_sse_project_change() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let (mut old_rx, old) = rig.hub.windows_readonly_watch(&session, token).unwrap();
    until(|| rig.root.join("watch-read").exists()).await;
    rig.view().await;
    old_rx.borrow_and_update();
    fs::remove_file(rig.root.join("watch-read")).unwrap();
    fs::write(rig.root.join("different-project"), "").unwrap();
    fs::write(rig.root.join("event-once"), "").unwrap();
    until(|| rig.root.join("watch-read").exists()).await;
    let result = tokio::time::timeout(Duration::from_secs(6), old_rx.changed()).await;
    assert!(
        matches!(result, Ok(Err(_))),
        "The old subscription must close without receiving Q: {result:?}"
    );
    assert!(!rig.hub.windows_subscription_current(&old));
    fs::remove_file(rig.root.join("watch-read")).unwrap();
    tokio::time::sleep(Duration::from_millis(2400)).await;
    assert!(!rig.root.join("watch-read").exists());
    let new_view = rig.view().await;
    assert_ne!(original["bindingToken"], new_view["bindingToken"]);
    let (mut rx, new) = rig
        .hub
        .windows_readonly_watch(&session, new_view["bindingToken"].as_str().unwrap())
        .unwrap();
    assert_eq!(rig.pinned(token).await.0, 409);
    assert!(rig.hub.windows_subscription_current(&new));
    assert!(!rig.hub.windows_subscription_current(&old));
    rig.overlap().await;
    tokio::time::timeout(Duration::from_secs(8), rx.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix2_hot_queue_project() {
    check_queue_project(false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix2_cold_queue_project() {
    check_queue_project(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix3_queue_second_endpoint() {
    check_queue_change(false, QueueChange::Endpoint).await;
}

async fn check_queue_project(cold: bool) {
    check_queue_change(cold, QueueChange::Project).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix4_hot_queue_first_conflict() {
    check_queue_change(false, QueueChange::SwitchBack).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix4_cold_queue_first_conflict() {
    check_queue_change(true, QueueChange::SwitchBack).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix5_cold_queue_published_conflict() {
    check_queue_change(true, QueueChange::PublishedConflict).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix5_cold_queue_newer_view() {
    check_queue_change(true, QueueChange::NewerView).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix5_cold_queue_read_busy() {
    check_queue_change(true, QueueChange::ReadBusy).await;
}

#[derive(PartialEq)]
enum QueueChange {
    Project,
    ColdLocation,
    ReinstallLocation,
    Endpoint,
    SwitchBack,
    PublishedConflict,
    NewerView,
    ReadBusy,
}

async fn check_queue_change(cold: bool, change: QueueChange) {
    use crate::database::dao::{opencode_actions as actions, opencode_outbox as queue};
    let _guard = opencode_observation::window_scope_test_lock();
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let alias = matches!(
        change,
        QueueChange::ColdLocation | QueueChange::ReinstallLocation
    );
    let mut rig = Rig::setup_location(false, alias).await;
    fs::write(rig.root.join("busy"), "100").unwrap();
    fs::write(
        rig.root.join("sent"),
        json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}}).to_string(),
    )
    .unwrap();
    let original = rig.view().await;
    let action = "act_queued_project";
    let (_, body) = rig.send(&original, action).await.unwrap();
    assert_eq!(body["state"], "queued", "{body}");
    let published = matches!(
        change,
        QueueChange::PublishedConflict | QueueChange::NewerView | QueueChange::ReadBusy
    );
    let other = "act_queued_same_revision";
    if matches!(
        change,
        QueueChange::PublishedConflict | QueueChange::NewerView
    ) {
        let (_, body) = rig.send(&rig.view().await, other).await.unwrap();
        assert_eq!(body["state"], "queued", "{body}");
        rig.hub.store().with(|conn| {
            let revision: String = conn
                .query_row(
                    "SELECT window_scope_revision FROM opencode_native_actions WHERE action_id=?1",
                    [action],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(actions::window_scope_matches(conn, other, &revision).unwrap());
        });
    }
    let frozen = |action: &str| {
        rig.hub.store().with(|conn| {
            conn.execute("UPDATE opencode_windows_queue_scopes SET paused=1", [])
                .unwrap();
            let send: super::super::outbox::FrozenSend =
                serde_json::from_str(&queue::frozen_json(conn, action).unwrap().unwrap()).unwrap();
            (
                actions::get_action_conn(conn, action).unwrap().unwrap(),
                actions::windows_send_binding_conn(conn, action)
                    .unwrap()
                    .unwrap(),
                send.command,
            )
        })
    };
    let (row, binding, command) = frozen(action);
    if cold {
        rig.hub
            .evict_scope_source_for_tests(original["bindingToken"].as_str().unwrap());
    }
    if change == QueueChange::ReinstallLocation {
        fs::remove_file(rig.root.join("seen-contract")).unwrap();
        let hold = rig.root.join("hold-second-contract");
        fs::write(&hold, "").unwrap();
        let switch = async {
            until(|| rig.root.join("second-contract-entered").exists()).await;
            fs::write(rig.root.join("alias-swap"), "").unwrap();
            fs::remove_file(hold).unwrap();
        };
        let pending = rig
            .hub
            .windows_queued_send_snapshot(&binding, &row, &command);
        let (rejected, ()) = tokio::join!(pending, switch);
        assert!(rejected.is_err());
        fs::remove_file(rig.root.join("alias-swap")).unwrap();
        let restored = rig
            .hub
            .windows_queued_send_snapshot(&binding, &row, &command)
            .await;
        assert!(
            restored.is_err(),
            "重新安装来源时的异位置证据不得被提前返回吞掉"
        );
        assert_eq!(
            rejected.err().unwrap().code,
            codes::OC_ROUTE_WINDOW_MISMATCH
        );
        assert_eq!(rig.writes(), 0);
        return;
    }
    if change != QueueChange::Project && !alias {
        fs::remove_file(rig.root.join("seen-contract")).unwrap();
        let phase = if published { "third" } else { "second" };
        let hold = rig.root.join(format!("hold-{phase}-contract"));
        fs::write(&hold, "").unwrap();
        let (first, alternate) = fixture_ports(&rig.root);
        if change == QueueChange::SwitchBack || published {
            let hub = rig.hub.clone();
            let pending = tokio::spawn(async move {
                let rejected = hub
                    .windows_queued_send_snapshot(&binding, &row, &command)
                    .await;
                (rejected, binding, row, command)
            });
            until(|| rig.root.join(format!("{phase}-contract-entered")).exists()).await;
            if change == QueueChange::ReadBusy {
                // 暂时让本测试库的修订列不可读，命中 verify_queue_membership 的读忙分支。
                rig.hub.store().with(|conn| conn.execute("ALTER TABLE opencode_native_actions RENAME COLUMN window_scope_revision TO unreadable_scope", []).unwrap());
                fs::remove_file(hold).unwrap();
                let (result, binding, row, command) = pending.await.unwrap();
                assert_eq!(result.err().unwrap().code, codes::OC_READ_BUSY);
                rig.hub.store().with(|conn| conn.execute("ALTER TABLE opencode_native_actions RENAME COLUMN unreadable_scope TO window_scope_revision", []).unwrap());
                rig.hub
                    .windows_queued_send_snapshot(&binding, &row, &command)
                    .await
                    .unwrap();
                assert_eq!(rig.writes(), 0);
                return;
            }
            let newer = if change == QueueChange::NewerView {
                fs::write(
                    rig.root.join("sent"),
                    json!({"id":"msg_newer","type":"user","text":"updated","time":{"created":101}})
                        .to_string(),
                )
                .unwrap();
                let newer = rig.view().await;
                assert_ne!(newer["messages"], original["messages"]);
                Some(newer)
            } else {
                None
            };
            rig.a.reconnect(&rig.root, alternate).await;
            fs::write(rig.root.join("hold-peer-conflict"), "").unwrap();
            fs::remove_file(hold).unwrap();
            rig.a.restore_after_conflict(&rig.root, first);
            let (rejected, binding, row, command) = pending.await.unwrap();
            if let Some(newer) = newer {
                let token = newer["bindingToken"].as_str().unwrap();
                assert_eq!(rig.hub.verified_members_for_tests(token), Some(1));
                let (status, current) = rig.pinned(token).await;
                assert_eq!(status, 200);
                assert_eq!(current["messages"], newer["messages"]);
            }
            let (row, binding, command) = if published {
                frozen(other)
            } else {
                (row, binding, command)
            };
            let restored = rig
                .hub
                .windows_queued_send_snapshot(&binding, &row, &command)
                .await;
            assert_eq!(
                rejected.err().unwrap().code,
                codes::OC_ROUTE_WINDOW_MISMATCH
            );
            assert_eq!(
                restored
                    .err()
                    .expect("切回原端点后同修订队列项不得恢复资格")
                    .code,
                codes::OC_ROUTE_WINDOW_MISMATCH
            );
            assert_eq!(rig.writes(), 0);
            return;
        }
        let switch = async {
            until(|| rig.root.join("second-contract-entered").exists()).await;
            rig.a.reconnect(&rig.root, alternate).await;
            fs::remove_file(rig.root.join("hold-second-contract")).unwrap();
        };
        let pending = rig
            .hub
            .windows_queued_send_snapshot(&binding, &row, &command);
        let (rejected, ()) = tokio::join!(pending, switch);
        assert!(rejected.is_err());
        rig.a.reconnect(&rig.root, first).await;
        let result = rig
            .hub
            .windows_queued_send_snapshot(&binding, &row, &command)
            .await;
        assert!(
            result.is_err(),
            "队首二次读取时已观察到对端变化，旧资格不得恢复"
        );
        assert_eq!(rig.writes(), 0);
        return;
    }
    let conflict = if alias {
        "alias-swap"
    } else {
        "different-project"
    };
    fs::write(rig.root.join(conflict), "").unwrap();
    let first = rig
        .hub
        .windows_queued_send_snapshot(&binding, &row, &command)
        .await
        .err()
        .unwrap();
    fs::remove_file(rig.root.join(conflict)).unwrap();
    let restored = rig
        .hub
        .windows_queued_send_snapshot(&binding, &row, &command)
        .await;
    assert!(
        restored.is_err(),
        "队列独立观察到项目变化，恢复旧项目后不能重获原资格，首次错误 {first:?}"
    );
    assert_eq!(first.code, codes::OC_ROUTE_WINDOW_MISMATCH);
    assert_eq!(rig.writes(), 0);
}

fn fixture_ports(root: &Path) -> (u16, u16) {
    let desc: Value =
        serde_json::from_slice(&fs::read(root.join("service.json")).unwrap()).unwrap();
    let first = reqwest::Url::parse(desc["url"].as_str().unwrap())
        .unwrap()
        .port()
        .unwrap();
    let alternate = fs::read_to_string(root.join("alternate-port"))
        .unwrap()
        .parse()
        .unwrap();
    (first, alternate)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix3_scope_moves_during_bridge() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap();
    let (first, alternate) = fixture_ports(&rig.root);
    let uri = format!(
        "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
        rig.id
    );
    fs::write(rig.root.join("hold-confirm"), "").unwrap();
    let switch = async {
        until(|| rig.root.join("confirm-entered").exists()).await;
        rig.a.reconnect(&rig.root, alternate).await;
        fs::remove_file(rig.root.join("hold-confirm")).unwrap();
    };
    let ((_, body), ()) = tokio::join!(get_json_with_binding(&rig.app, &uri, token), switch);
    assert_ne!(body["operationDecisions"]["send"]["allowed"], true);
    rig.a.reconnect(&rig.root, first).await;
    let restored = rig.view().await;
    assert_ne!(
        original["capabilityRevision"],
        restored["capabilityRevision"]
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix3_transient_unresolved() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap();
    let (first, _) = fixture_ports(&rig.root);
    rig.a.reconnect(&rig.root, 0).await;
    assert_eq!(rig.pinned(token).await.0, 409);
    rig.a.reconnect(&rig.root, first).await;
    let (status, restored) = rig.pinned(token).await;
    assert_eq!(status, 200);
    assert_eq!(
        original["capabilityRevision"],
        restored["capabilityRevision"]
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix3_contract_second_project() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap();
    fs::write(rig.root.join("no-send"), "").unwrap();
    fs::write(rig.root.join("hold-confirm"), "").unwrap();
    let switch = async {
        until(|| rig.root.join("confirm-entered").exists()).await;
        fs::write(rig.root.join("different-project"), "").unwrap();
        fs::remove_file(rig.root.join("hold-confirm")).unwrap();
    };
    let ((status, body), ()) = tokio::join!(rig.pinned(token), switch);
    assert_eq!(status, 409, "{body}");
    assert!(body["messages"].is_null());
    fs::remove_file(rig.root.join("different-project")).unwrap();
    fs::remove_file(rig.root.join("no-send")).unwrap();
    let restored = rig.view().await;
    assert_ne!(
        original["capabilityRevision"],
        restored["capabilityRevision"]
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix4_sse_contract_second_peer() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap();
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let (mut rx, old) = rig.hub.windows_readonly_watch(&session, token).unwrap();
    until(|| rig.root.join("watch-read").exists()).await;
    rig.view().await;
    rx.borrow_and_update();
    let (first, alternate) = fixture_ports(&rig.root);
    fs::write(rig.root.join("no-send"), "").unwrap();
    fs::write(rig.root.join("hold-confirm"), "").unwrap();
    fs::write(rig.root.join("event-once"), "").unwrap();
    until(|| rig.root.join("confirm-entered").exists()).await;
    fs::write(rig.root.join("hold-session-read"), "").unwrap();
    fs::remove_file(rig.root.join("hold-confirm")).unwrap();
    until(|| rig.root.join("session-read-entered").exists()).await;
    rig.a.reconnect(&rig.root, alternate).await;
    fs::write(rig.root.join("hold-peer-conflict"), "").unwrap();
    fs::remove_file(rig.root.join("hold-session-read")).unwrap();
    rig.a.restore_after_conflict(&rig.root, first);
    let result = tokio::time::timeout(Duration::from_secs(3), rx.changed()).await;
    assert!(
        matches!(result, Ok(Err(_))),
        "An endpoint change on the second read must close the old subscription: {result:?}"
    );
    assert!(!rig.hub.windows_subscription_current(&old));
    fs::remove_file(rig.root.join("no-send")).unwrap();
    let restored = rig.view().await;
    assert_ne!(
        original["capabilityRevision"],
        restored["capabilityRevision"]
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix4_get_first_conflict() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let original = rig.view().await;
    let token = original["bindingToken"].as_str().unwrap().to_owned();
    let (first, alternate) = fixture_ports(&rig.root);
    fs::write(rig.root.join("hold-session-read"), "").unwrap();
    let app = rig.app.clone();
    let uri = format!(
        "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
        rig.id
    );
    let pending = tokio::spawn(async move { get_json_with_binding(&app, &uri, &token).await });
    until(|| rig.root.join("session-read-entered").exists()).await;
    rig.a.reconnect(&rig.root, alternate).await;
    fs::write(rig.root.join("hold-peer-conflict"), "").unwrap();
    fs::remove_file(rig.root.join("hold-session-read")).unwrap();
    rig.a.restore_after_conflict(&rig.root, first);
    let (_, body) = pending.await.unwrap();
    assert_ne!(body["operationDecisions"]["send"]["allowed"], true);
    let restored = rig.view().await;
    assert_ne!(
        original["capabilityRevision"],
        restored["capabilityRevision"]
    );
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_fix4_unpinned_discovery_conflict() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let original = rig.view().await;
    let (first, alternate) = fixture_ports(&rig.root);
    rig.a.reconnect(&rig.root, alternate).await;
    let (_, body) = get_json(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/view?session_id={SID}&windowIdentity={}",
            rig.id
        ),
    )
    .await;
    assert_ne!(body["operationDecisions"]["send"]["allowed"], true);
    rig.a.reconnect(&rig.root, first).await;
    let restored = rig.view().await;
    assert_ne!(
        original["capabilityRevision"],
        restored["capabilityRevision"]
    );
    assert_eq!(rig.writes(), 0);
}

impl Rig {
    async fn shared_views(&self) -> (Value, String, Value) {
        self.overlap().await;
        let first = self.view().await;
        if !self.root.join("pending").exists() {
            assert_eq!(
                first["operationDecisions"]["send"]["allowed"], true,
                "兄弟窗未开详情时仍须核实"
            );
        }
        assert_eq!(first["admissionEvidence"]["sharedSession"], true);
        let id = self
            .hub
            .windows_opened_sessions_checked(SID)
            .unwrap()
            .into_iter()
            .find(|w| w.pid == self.b.pid)
            .unwrap()
            .identity;
        let (status, second) = get_json(
            &self.app,
            &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={id}"),
        )
        .await;
        assert_eq!(status, 200, "{second}");
        assert_eq!(second["admissionEvidence"]["sharedSession"], true);
        assert_ne!(first["bindingToken"], second["bindingToken"]);
        assert_ne!(first["capabilityRevision"], second["capabilityRevision"]);
        (first, id, second)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_send() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (first, id, second) = rig.shared_views().await;
    for view in [&first, &second] {
        for op in [
            "send",
            "permission_once",
            "permission_reject",
            "answer_group",
            "set_agent",
            "stop_session",
        ] {
            assert_eq!(view["operationDecisions"][op]["allowed"], true, "{op}");
        }
        for op in ["permission_always", "promote_inbox", "retract"] {
            assert_eq!(view["operationDecisions"][op]["allowed"], false, "{op}");
        }
    }
    let body = send_payload(
        "act_shared_send",
        SID,
        second["bindingToken"].as_str().unwrap(),
        "local fixture",
        "queue",
        vec![],
    );
    let (status, receipt) = post_action(
        &rig.app,
        Some(&id),
        body.clone(),
        second["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "confirmed", "{receipt}");
    assert_eq!(rig.writes(), 1);
    let refreshed = rig.view().await;
    assert_eq!(stage_state(&refreshed, "S8"), ("idle".into(), None));
    let query = format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={id}");
    let confirmed = ("ok".into(), Some("confirmed".into()));
    assert_eq!(
        stage_state(&get_json(&rig.app, &query).await.1, "S8"),
        confirmed
    );
    for key in [Some(rig.id.as_str()), None] {
        let (status, replay) = post_action(
            &rig.app,
            key,
            body.clone(),
            second["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(replay["state"], "confirmed");
        assert_eq!(replay["nativeId"], receipt["nativeId"]);
        assert_eq!(stage_state(&rig.view().await, "S8"), ("idle".into(), None));
        assert_eq!(
            stage_state(&get_json(&rig.app, &query).await.1, "S8"),
            confirmed
        );
        assert_eq!(rig.writes(), 1);
    }
    assert_ne!(refreshed["messages"], first["messages"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_s8_late_and_binding() {
    use crate::services::opencode_native::connectivity::ConnectivityStage;
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let a = rig.view().await;
    let token = a["bindingToken"].as_str().unwrap();
    let generation = rig.hub.s8_generation(None);
    let late = rig.hub.s8_ticket(generation, SID, None, token).unwrap();
    assert!(rig
        .hub
        .s8_ticket(generation, SID, None, "missing")
        .is_none());
    let body = send_payload(
        "act_s8_implicit",
        SID,
        token,
        "local fixture",
        "queue",
        vec![],
    );
    let (status, receipt) = post_action(
        &rig.app,
        None,
        body.clone(),
        a["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "confirmed");
    let confirmed = ("ok".into(), Some("confirmed".into()));
    assert_eq!(stage_state(&rig.view().await, "S8"), confirmed);
    let idle = ConnectivityStage::s8_idle();
    let window = Some(rig.id.as_str());
    assert_eq!(rig.hub.last_s8_stage(SID, window, None), idle);
    assert_eq!(rig.hub.last_s8_stage(SID, window, Some("changed")), idle);
    let failed = ConnectivityStage {
        id: "S8",
        key: "action_pipeline",
        status: "fail",
        reason_code: Some("preflight_blocked"),
    };
    rig.hub.record_s8_stage(late, failed);
    assert_eq!(stage_state(&rig.view().await, "S8"), confirmed);
    let fresh = rig.hub.s8_ticket(generation, SID, window, token).unwrap();
    let _read_only = rig.hub.s8_ticket(generation, SID, window, token).unwrap();
    rig.hub.record_s8_stage(fresh, failed);
    assert_eq!(rig.hub.last_s8_stage(SID, window, None), failed);
    let (status, replay) = post_action(
        &rig.app,
        window,
        body,
        a["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(replay["state"], "confirmed");
    assert_eq!(
        stage_state(&rig.view().await, "S8"),
        ("fail".into(), Some("preflight_blocked".into()))
    );
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_s8_permit_replay() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let (a, peer, b) = rig.shared_views().await;
    let action = "act_s8_permit";
    let mutex = rig.hub.action_permit(action);
    let held = mutex.lock().await;
    let first = rig.send(&a, action);
    until(|| Arc::strong_count(&mutex) == 2).await;
    let app = rig.app.clone();
    let query = format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={peer}");
    let body = send_payload(
        action,
        SID,
        b["bindingToken"].as_str().unwrap(),
        "local fixture",
        "queue",
        vec![],
    );
    let echo = tokio::spawn(async move {
        post_action(
            &app,
            Some(&peer),
            body,
            b["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await
    });
    until(|| Arc::strong_count(&mutex) == 3).await;
    drop(held);
    for response in [first, echo] {
        let (status, receipt) = response.await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(receipt["state"], "confirmed");
    }
    assert_eq!(rig.writes(), 1);
    assert_eq!(
        stage_state(&rig.view().await, "S8"),
        ("ok".into(), Some("confirmed".into()))
    );
    assert_eq!(
        stage_state(&get_json(&rig.app, &query).await.1, "S8"),
        ("idle".into(), None)
    );
    rig.hub.stop_outbox_for_listener(rig.listener);
    rig.hub.revoke_http_bound_token(rig.listener);
    rig.hub
        .wait_outbox_listener_stopped(rig.listener, Duration::from_secs(2))
        .await
        .unwrap();
    rig.listener = rig.hub.reserve_http_bound_token();
    assert!(rig.hub.publish_http_listener_once(rig.listener));
    rig.hub
        .start_outbox_for_listener(Arc::new(Vec::new), rig.listener);
    until(|| rig.hub.windows_bound_ready_for_tests()).await;
    assert_eq!(stage_state(&rig.view().await, "S8"), ("idle".into(), None));
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_racing_replies() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    for mode in ["once", "reject", "exact"] {
        let rig = Rig::setup(false).await;
        let form = mode == "exact";
        let missing = if form { "permission" } else { "form" };
        let mut contract = operation_contract();
        contract["paths"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("/api/session/{{sessionID}}/{missing}"))
            .unwrap();
        fs::write(rig.root.join("contract"), contract.to_string()).unwrap();
        fs::write(rig.root.join("pending"), "").unwrap();
        fs::write(rig.root.join("resolved"), mode).unwrap();
        let (a, b_id, b) = rig.shared_views().await;
        let submit = |id: String, view: Value, action: &'static str, choice: &'static str| {
            let app = rig.app.clone();
            async move {
                let item = &view["pending"][0];
                let operation = if form {
                    json!({"kind":"answer","formId":"frm-scope","contextToken":item["context_token"],"answers":{"q":{"kind":"text","value":"red"},"tags":{"kind":"multi","value":["a","b"]}}})
                } else {
                    json!({"kind":"decide","requestId":"perm-scope","contextToken":item["context_token"],"decision":choice})
                };
                post_action(&app,Some(&id),json!({"actionId":action,"sessionId":SID,"bindingToken":view["bindingToken"],"operation":operation}),view["capabilityRevision"].as_str(),item["objectRevision"].as_str(),None).await
            }
        };
        if !form {
            let (_, result) =
                submit(rig.id.clone(), a.clone(), "act_shared_always", "always").await;
            assert_ne!(result["state"], "confirmed");
            assert_eq!(rig.writes(), 0);
        }
        // 第一张卡已占用原请求，第二张卡带自己的新鲜绑定提交反向决定。
        fs::write(rig.root.join("hold"), "").unwrap();
        let first = tokio::spawn(submit(rig.id.clone(), a, "act_shared_first", mode));
        until(|| rig.root.join("entered").exists() || first.is_finished()).await;
        if !rig.root.join("entered").exists() {
            panic!("{mode}: {:?}", first.await);
        }
        let second = tokio::spawn(submit(
            b_id,
            b,
            "act_shared_other",
            if mode == "reject" { "once" } else { "reject" },
        ));
        // 第二个读取与原动作共用路由锁，不能在释放首项前死等响应。
        tokio::time::sleep(Duration::from_millis(100)).await;
        fs::remove_file(rig.root.join("hold")).unwrap();
        let (_, other) = second.await.unwrap();
        let (_, receipt) = first.await.unwrap();
        assert_ne!(other["state"], "confirmed", "{other}");
        assert_ne!(other["reasonCode"], codes::OC_TRANSPORT_TIMEOUT, "{other}");
        assert_eq!(receipt["state"], "confirmed", "{mode} {receipt} {other}");
        assert_eq!(rig.writes(), 1);
        assert!(rig.view().await["pending"].as_array().unwrap().is_empty());
        rig.hub.stop_bridge().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_attachments() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    // 单窗支持的其它附件即使原窗、设备和对象都未变，也不能借给共享写。
    let single = rig.view().await;
    let (status, pdf) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "single.pdf",
        b"%PDF-1.7",
        single["bindingToken"].as_str().unwrap(),
        single["capabilityRevision"].as_str().unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{pdf}");
    let (a, b_id, b) = rig.shared_views().await;
    let pdf_body = send_payload(
        "act_shared_single_pdf",
        SID,
        a["bindingToken"].as_str().unwrap(),
        "local fixture",
        "queue",
        vec![pdf["objectId"].as_str().unwrap().to_owned()],
    );
    let (status, rejected) = post_action(
        &rig.app,
        Some(&rig.id),
        pdf_body,
        a["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_ne!(status, 200, "{rejected}");
    assert_eq!(rig.writes(), 0);
    let mut objects = vec![];
    for (name, bytes, ok) in [
        ("test.pdf", b"%PDF-1.7".as_slice(), false),
        ("fake.png", b"%PDF-1.7", false),
        ("pixel.png", TINY_PNG, true),
        ("note.txt", b"local", true),
    ] {
        let (status, reply) = upload_native_attachment(
            &rig.app,
            SID,
            Some(&rig.id),
            name,
            bytes,
            a["bindingToken"].as_str().unwrap(),
            a["capabilityRevision"].as_str().unwrap(),
        )
        .await;
        assert_eq!(status == 200, ok, "{name}: {status} {reply}");
        if ok {
            objects.push(reply["objectId"].as_str().unwrap().to_owned());
        }
    }
    for (id, view, action, ok) in [
        (&b_id, &b, "act_shared_wrong_window", false),
        (&rig.id, &a, "act_shared_attachment", true),
    ] {
        let body = send_payload(
            action,
            SID,
            view["bindingToken"].as_str().unwrap(),
            "local fixture",
            "queue",
            objects.clone(),
        );
        let (status, reply) = post_action(
            &rig.app,
            Some(id),
            body,
            view["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await;
        assert_eq!(status == 200, ok, "{status} {reply}");
        assert_eq!(rig.writes(), usize::from(ok), "{reply}");
    }
    let payload: Value =
        serde_json::from_slice(&fs::read(rig.root.join("sent-files")).unwrap()).unwrap();
    for (i, (mime, bytes)) in [("image/png", TINY_PNG), ("text/plain", b"local")]
        .into_iter()
        .enumerate()
    {
        use base64::Engine as _;
        let uri = format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        assert_eq!(payload[i]["uri"], uri, "{payload}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_held_mode() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.overlap().await;
    let guard = rig
        .hub
        .outbox_runtime()
        .session_lock(SID)
        .lock_owned()
        .await;
    let view = rig.view().await;
    let app = rig.app.clone();
    let id = rig.id.clone();
    let pending = tokio::spawn(async move {
        post_action(&app,Some(&id),json!({"actionId":"act_shared_mode","sessionId":SID,"bindingToken":view["bindingToken"],"operation":{"kind":"set_agent","agent":"plan"}}),view["capabilityRevision"].as_str(),None,None).await
    });
    until(|| rig.hub.store().with(|conn|conn.query_row("SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE action_id='act_shared_mode')",[],|r|r.get::<_,bool>(0)).unwrap())).await;
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(rig.writes(), 0);
    fs::write(rig.root.join("busy"), "100").unwrap();
    drop(guard);
    assert_ne!(pending.await.unwrap().1["state"], "settled");
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_mode() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.overlap().await;
    fix2_mode_seal(&rig, "idle").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s8_f1_new_claim_conflict_is_window_scoped() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    let (a, peer_id, peer) = rig.shared_views().await;
    assert_eq!(stage_state(&peer, "S8"), ("idle".into(), None));
    let token = a["bindingToken"].as_str().unwrap();
    let uri = format!(
        "/m/api/v1/opencode/outbox?session_id={SID}&windowIdentity={}",
        rig.id
    );
    let (status, out) = get_json_with_binding(&rig.app, &uri, token).await;
    assert_eq!(status, 200);
    let pause = json!({"actionId":"act_s8_f1_pause","sessionId":SID,"bindingToken":token,
        "operation":{"kind":"set_outbox_paused","paused":true,"expectedRevision":out["revision"]}});
    let (status, paused) = post_action(
        &rig.app,
        Some(&rig.id),
        pause,
        a["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{paused}");
    assert_eq!(paused["state"], "settled");
    let (status, queued) = rig
        .send(&rig.view().await, "act_s8_f1_queue")
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(queued["state"], "queued");
    let (status, out) = get_json_with_binding(&rig.app, &uri, token).await;
    assert_eq!(status, 200);
    assert_eq!(out["paused"], true);
    let rev = out["items"][0]["rowRevision"].as_str().unwrap();
    let current = rig.view().await;
    let prior = ("pending".into(), Some("queued_busy".into()));
    assert_eq!(stage_state(&current, "S8"), prior);
    for id in ["act_s8_f1_queue", "act_s8_f1_claim"] {
        let body = json!({"actionId":id,"sessionId":SID,"bindingToken":token,
            "operation":{"kind":"prioritize_outbox","targetActionId":"act_s8_f1_queue","expectedState":"idle"}});
        let (status, err) = post_action(
            &rig.app,
            Some(&rig.id),
            body,
            current["capabilityRevision"].as_str(),
            None,
            Some(rev),
        )
        .await;
        assert_eq!(status, 409, "{err}");
        assert_eq!(err["reasonCode"], "OC_ACTION_CONFLICT");
        let conflict = ("fail".into(), Some("claim_conflict".into()));
        assert_eq!(stage_state(&err, "S8"), conflict);
        let (status, sibling) = get_json(
            &rig.app,
            &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={peer_id}"),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(stage_state(&sibling, "S8"), stage_state(&peer, "S8"));
        assert_eq!(rig.writes(), 0);
        let expected = if id == "act_s8_f1_queue" {
            prior.clone()
        } else {
            conflict
        };
        assert_eq!(stage_state(&rig.view().await, "S8"), expected, "{id}");
    }
    rig.hub.store().with(|conn| {
        let intact: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
             WHERE a.action_id='act_s8_f1_queue' AND a.state='queued' AND o.command_json IS NOT NULL AND o.dispatch_seq_v1 IS NULL)
             AND NOT EXISTS(SELECT 1 FROM opencode_native_action_timings WHERE action_id='act_s8_f1_claim')",
             [], |row| row.get(0)).unwrap();
        assert!(intact);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_s8_steer_then_rebind() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("busy"), "100").unwrap();
    let (a, peer_id, peer) = rig.shared_views().await;
    let token = a["bindingToken"].as_str().unwrap();
    let (status, queued) = rig.send(&a, "act_s8_queue").await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(queued["state"], "queued");
    let (status, outbox) = get_json_with_binding(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/outbox?session_id={SID}&windowIdentity={}",
            rig.id
        ),
        token,
    )
    .await;
    assert_eq!(status, 200);
    let row = &outbox["items"][0];
    assert_eq!(row["actionId"], "act_s8_queue");
    let revision = row["rowRevision"].as_str().unwrap();
    let current = rig.view().await;
    let prior = &assert_stages_shape(&current)[7];
    assert_eq!(prior["key"], "action_pipeline");
    assert_eq!(prior["status"], "pending");
    assert_eq!(prior["reasonCode"], "queued_busy");
    for (identity, operation, row_revision, code, reason) in [
        (
            &rig.id,
            json!({"kind":"promote_inbox","itemId":"msg_nonexistent"}),
            None,
            codes::OC_BINDING_STALE,
            "the native inbox item revision changed",
        ),
        (
            &rig.id,
            json!({"kind":"prioritize_outbox","targetActionId":"act_s8_missing","expectedState":"busy"}),
            None,
            codes::OC_BINDING_STALE,
            "the outbox row revision changed",
        ),
        (
            &rig.id,
            json!({"kind":"prioritize_outbox","targetActionId":"act_s8_queue","expectedState":"idle"}),
            Some(revision),
            "OC_ACTION_CONFLICT",
            "the session is no longer idle",
        ),
        (
            &peer_id,
            json!({"kind":"rebind_outbox","targetActionId":"act_s8_queue"}),
            Some(revision),
            codes::OC_BINDING_STALE,
            "the local queue binding belongs to another window",
        ),
    ] {
        let (status, error) = post_action(&rig.app, Some(identity),
            json!({"actionId":"act_s8_early","sessionId":SID,"bindingToken":token,"operation":operation}),
            current["capabilityRevision"].as_str(), None, row_revision).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error["error"], code);
        assert_eq!(error["reasonCode"], code);
        assert_eq!(error["reason"], reason);
        let stages = error["connectivityStages"]
            .as_array()
            .expect("preflight stages");
        assert_eq!(stages.len(), 8);
        assert!(stages[..7].iter().all(|s| s["status"] == "skipped"));
        assert_eq!(
            stage_state(&error, "S8"),
            ("fail".into(), Some("preflight_blocked".into()))
        );
        assert_eq!(&rig.view().await["connectivityStages"][7], prior);
    }
    let (status, lost) = get_json(
        &rig.app,
        &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity=unknown"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(lost["reasonCode"], codes::OC_BINDING_STALE);
    assert_eq!(
        stage_state(&lost, "S7"),
        ("fail".into(), Some("view_rejected".into()))
    );
    assert_eq!(stage_state(&lost, "S8"), ("idle".into(), None));
    assert_eq!(&rig.view().await["connectivityStages"][7], prior);
    let steer = send_payload("act_s8_steer", SID, token, "local fixture", "steer", vec![]);
    let rebind = json!({"actionId":"act_s8_rebind","sessionId":SID,"bindingToken":token,
        "operation":{"kind":"rebind_outbox","targetActionId":"act_s8_queue"}});
    for (body, rev, expected) in [
        (steer.clone(), None, "d24_blocked"),
        (rebind.clone(), Some(revision), "preflight_blocked"),
        (rebind.clone(), Some(revision), "preflight_blocked"),
        (steer, None, "d24_blocked"),
    ] {
        let current = rig.view().await;
        assert!(current["bindingToken"] == token);
        let (status, error) = post_action(
            &rig.app,
            Some(&rig.id),
            body,
            current["capabilityRevision"].as_str(),
            None,
            rev,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            error["reasonCode"],
            codes::OC_GATE_SEMANTICS_UNPROVEN,
            "{expected} {:?}",
            error["reason"]
        );
        for result in [&error, &rig.view().await] {
            assert_eq!(
                stage_state(result, "S8"),
                ("fail".into(), Some(expected.into()))
            );
        }
        let (status, sibling) = get_json(
            &rig.app,
            &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={peer_id}"),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(stage_state(&sibling, "S8"), stage_state(&peer, "S8"));
        assert_eq!(rig.writes(), 0);
    }
    let (status, tombstone) = post_action(
        &rig.app,
        Some(&rig.id),
        rebind,
        current["capabilityRevision"].as_str(),
        None,
        Some(revision),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        stage_state(&tombstone, "S8"),
        ("fail".into(), Some("preflight_blocked".into()))
    );
    assert_eq!(
        stage_state(&rig.view().await, "S8"),
        ("fail".into(), Some("d24_blocked".into()))
    );
    rig.hub.store().with(|conn| {
        let intact: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM opencode_native_rejections WHERE action_id='act_s8_rebind' AND reason_code=?1)
             AND NOT EXISTS(SELECT 1 FROM opencode_native_actions WHERE action_id IN ('act_s8_rebind','act_s8_steer'))
             AND NOT EXISTS(SELECT 1 FROM opencode_rebind_evidence)
             AND EXISTS(SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a USING(action_id,session_id)
             WHERE a.action_id='act_s8_queue' AND a.state='queued' AND o.command_json IS NOT NULL AND o.dispatch_seq_v1 IS NULL)",
             [codes::OC_GATE_SEMANTICS_UNPROVEN], |row| row.get(0)).unwrap();
        assert!(intact);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_busy_stop() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    fs::write(rig.root.join("busy"), "100").unwrap();
    fs::write(
        rig.root.join("sent"),
        json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}}).to_string(),
    )
    .unwrap();
    let (a, b_id, b) = rig.shared_views().await;
    let subscribe = |pid, view: &Value| {
        rig.hub
            .windows_readonly_watch(
                &make_session(SID, &rig.root.join("project"), pid),
                view["bindingToken"].as_str().unwrap(),
            )
            .unwrap()
    };
    let (mut ra, _wa) = subscribe(rig.a.pid, &a);
    let (mut rb, _wb) = subscribe(rig.b.pid, &b);
    until(|| rig.root.join("watch-read").exists()).await;
    ra.borrow_and_update();
    rb.borrow_and_update();
    let (_, receipt) = rig.send(&a, "act_shared_busy").await.unwrap();
    assert_eq!(receipt["state"], "queued", "{receipt}");
    assert_eq!(rig.writes(), 0);
    let (status, outbox) = get_json_with_binding(
        &rig.app,
        &format!("/m/api/v1/opencode/outbox?session_id={SID}&windowIdentity={b_id}"),
        b["bindingToken"].as_str().unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{outbox}");
    assert!(outbox["items"].as_array().unwrap().is_empty(), "{outbox}");
    let (status,stop)=post_action(&rig.app,Some(&b_id),json!({"actionId":"act_shared_stop","sessionId":SID,"bindingToken":b["bindingToken"],"operation":{"kind":"stop_session"}}),b["capabilityRevision"].as_str(),b["objectRevision"].as_str(),None).await;
    assert_eq!(status, 200, "{stop}");
    assert_eq!(stop["state"], "settled", "{stop}");
    assert_eq!(rig.writes(), 1);
    fs::write(rig.root.join("event-once"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::try_join!(ra.changed(), rb.changed()).unwrap();
    })
    .await
    .expect("两窗都应收到停止状态变化");
    let (after_a, _, after_b) = rig.shared_views().await;
    for v in [after_a, after_b] {
        assert_eq!(v["runtimeState"], "idle");
        assert_eq!(v["messages"], a["messages"]);
    }
    let scope = rig
        .hub
        .store()
        .with(|conn| {
            crate::database::dao::opencode_outbox::windows_action_scope(conn, "act_shared_busy")
        })
        .unwrap()
        .unwrap()
        .0;
    let epoch = rig.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let _ = rig
        .hub
        .flush_outbox_scoped(&session, epoch, Some(&scope))
        .await;
    assert_eq!(rig.writes(), 1);
    let (_, outbox) = get_json_with_binding(
        &rig.app,
        &format!(
            "/m/api/v1/opencode/outbox?session_id={SID}&windowIdentity={}",
            rig.id
        ),
        a["bindingToken"].as_str().unwrap(),
    )
    .await;
    assert_eq!(outbox["items"][0]["text"], "local fixture", "{outbox}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_changed_sibling_before_send() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let (a, b_id, b) = rig.shared_views().await;
    fs::write(rig.root.join("hold"), "").unwrap();
    let pending = rig.send(&a, "act_shared_moved");
    until(|| rig.root.join("entered").exists() || pending.is_finished()).await;
    assert!(rig.root.join("entered").exists());
    let (first, alternate) = fixture_ports(&rig.root);
    rig.b.reconnect(&rig.root, alternate).await;
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (_, receipt) = pending.await.unwrap();
    assert_ne!(receipt["state"], "confirmed", "{receipt}");
    assert_eq!(rig.writes(), 0);
    rig.b.reconnect(&rig.root, first).await;
    // 旁观窗从未认领路由，避免把 A 首次认领导致的版本变化当作成员失效。
    let (status, fresh) = get_json(
        &rig.app,
        &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={b_id}"),
    )
    .await;
    assert_eq!(status, 200);
    assert_ne!(b["capabilityRevision"], fresh["capabilityRevision"]);
    for (view, action, expected) in [
        (&b, "act_sibling_stale", false),
        (&fresh, "act_sibling_fresh", true),
    ] {
        let body = send_payload(
            action,
            SID,
            view["bindingToken"].as_str().unwrap(),
            "local fixture",
            "queue",
            vec![],
        );
        let (_, result) = post_action(
            &rig.app,
            Some(&b_id),
            body,
            view["capabilityRevision"].as_str(),
            None,
            None,
        )
        .await;
        assert_eq!(result["state"] == "confirmed", expected, "{result}");
        assert_eq!(rig.writes(), usize::from(expected));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2_worker_cannot_block_live_send() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    rig.overlap().await;
    let view = rig.view().await;
    fs::write(rig.root.join("hold"), "").unwrap();
    let pending = rig.send(&view, "act_shared_inflight");
    until(|| rig.root.join("entered").exists() || pending.is_finished()).await;
    assert!(rig.root.join("entered").exists());
    let scope = rig
        .hub
        .store()
        .with(|conn| {
            crate::database::dao::opencode_outbox::windows_action_scope(conn, "act_shared_inflight")
        })
        .unwrap()
        .unwrap()
        .0;
    let epoch = rig.hub.outbox_runtime().epoch.load(Ordering::SeqCst);
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let worker = rig
        .hub
        .flush_outbox_scoped(&session, epoch, Some(&scope))
        .await;
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (_, receipt) = pending.await.unwrap();
    assert_eq!(receipt["state"], "confirmed", "{receipt}, {worker:?}");
    assert_eq!(rig.writes(), 1);
}

impl Rig {
    async fn assert_b_revision_changed(&self, id: &str, original: &Value) {
        let (status, fresh) = get_json(
            &self.app,
            &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={id}"),
        )
        .await;
        assert_eq!(status, 200, "{fresh}");
        assert_eq!(fresh["admissionEvidence"]["sharedSession"], true);
        assert_ne!(
            original["capabilityRevision"], fresh["capabilityRevision"],
            "旁观窗旧修订不得复活"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f1_stop_before() {
    stop_location_conflict(StopLocation::AliasBefore).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f1_stop_after() {
    stop_location_conflict(StopLocation::AliasAfter).await;
}
#[derive(PartialEq)]
enum StopLocation {
    AliasBefore,
    AliasAfter,
    Retarget,
    Missing,
}

async fn stop_location_conflict(change: StopLocation) {
    let after = change == StopLocation::AliasAfter;
    let retarget = matches!(change, StopLocation::Retarget | StopLocation::Missing);
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(true, true).await;
    fs::write(rig.root.join("busy"), "100").unwrap();
    fs::write(
        rig.root.join("sent"),
        json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}}).to_string(),
    )
    .unwrap();
    let (a, id, b) = rig.shared_views().await;
    let body = json!({"actionId":"act_scope_stop","sessionId":SID,"bindingToken":a["bindingToken"],"operation":{"kind":"stop_session"}});
    let app = rig.app.clone();
    let window = rig.id.clone();
    let post = tokio::spawn(async move {
        post_action(
            &app,
            Some(&window),
            body,
            a["capabilityRevision"].as_str(),
            a["objectRevision"].as_str(),
            None,
        )
        .await
    });
    let reached = tokio::time::timeout(Duration::from_secs(10), rig.hold.started.notified()).await;
    if retarget {
        if change == StopLocation::Retarget {
            fs::create_dir(rig.root.join("new-project")).unwrap();
        }
        fs::remove_file(rig.root.join("project")).unwrap();
        std::os::unix::fs::symlink(rig.root.join("new-project"), rig.root.join("project")).unwrap();
    } else {
        fs::write(
            rig.root
                .join(if after { "swap-on-stop" } else { "alias-swap" }),
            "",
        )
        .unwrap();
    }
    rig.hold.release.store(true, Ordering::SeqCst);
    let (_, receipt) = post.await.unwrap();
    assert!(reached.is_ok(), "{receipt}");
    assert_eq!(rig.writes(), usize::from(after), "{receipt}");
    assert_eq!(receipt["state"], "unconfirmed", "{receipt}");
    if retarget {
        fs::remove_file(rig.root.join("project")).unwrap();
        std::os::unix::fs::symlink(rig.root.join("real-project"), rig.root.join("project"))
            .unwrap();
    } else {
        fs::remove_file(rig.root.join("alias-swap")).unwrap();
    }
    if change == StopLocation::Missing {
        let (status, restored) = get_json(
            &rig.app,
            &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={id}"),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            b["capabilityRevision"], restored["capabilityRevision"],
            "目录解析失败没有换代证据"
        );
        return;
    }
    rig.assert_b_revision_changed(&id, &b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f1_dispatch_endpoint() {
    check_dispatch_conflict(false, false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f1_upload_endpoint() {
    check_dispatch_conflict(false, true).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f1_seal_project() {
    check_dispatch_conflict(true, false).await;
}

async fn check_dispatch_conflict(seal: bool, upload: bool) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    let (a, id, b) = rig.shared_views().await;
    let hold = rig
        .root
        .join(if seal { "hold" } else { "hold-session-read" });
    let entered = rig.root.join(if seal {
        "entered"
    } else {
        "session-read-entered"
    });
    fs::write(&hold, "").unwrap();
    let pending = if upload {
        let app = rig.app.clone();
        let window = rig.id.clone();
        tokio::spawn(async move {
            upload_native_attachment(
                &app,
                SID,
                Some(&window),
                "test.txt",
                b"data",
                a["bindingToken"].as_str().unwrap(),
                a["capabilityRevision"].as_str().unwrap(),
            )
            .await
        })
    } else {
        rig.send(&a, "act_d2f1_conflict")
    };
    until(|| entered.exists() || pending.is_finished()).await;
    assert!(entered.exists());
    let (first, other) = fixture_ports(&rig.root);
    if seal {
        fs::write(rig.root.join("different-project"), "").unwrap();
    } else {
        rig.a.reconnect(&rig.root, other).await;
    }
    fs::remove_file(&hold).unwrap();
    let (_, reply) = pending.await.unwrap();
    assert_ne!(reply["state"], "confirmed", "{reply}");
    assert!(reply["objectId"].is_null());
    assert_eq!(rig.writes(), 0);
    if seal {
        fs::remove_file(rig.root.join("different-project")).unwrap();
    } else {
        rig.a.reconnect(&rig.root, first).await;
    }
    rig.assert_b_revision_changed(&id, &b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f1_mode_subscribers() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let (a, id, b) = rig.shared_views().await;
    let subscribe = |pid, view: &Value| {
        rig.hub
            .windows_readonly_watch(
                &make_session(SID, &rig.root.join("project"), pid),
                view["bindingToken"].as_str().unwrap(),
            )
            .unwrap()
    };
    let (mut ra, _a) = subscribe(rig.a.pid, &a);
    let (mut rb, _b) = subscribe(rig.b.pid, &b);
    until(|| rig.root.join("watch-read").exists()).await;
    let start_a = *ra.borrow_and_update();
    let start_b = *rb.borrow_and_update();
    fix2_mode_seal(&rig, "idle").await;
    // 写入结果独立更新原窗 S8，尚未投递会话模式事件。
    assert!(ra.has_changed().unwrap());
    assert_eq!(*ra.borrow_and_update(), start_a + 1);
    assert!(!rb.has_changed().unwrap());
    let s8 = rig
        .hub
        .last_s8_stage(SID, Some(&rig.id), a["bindingToken"].as_str());
    assert_eq!(
        (s8.status, s8.reason_code),
        ("ok", Some("agent_configured"))
    );
    let peer = rig
        .hub
        .last_s8_stage(SID, Some(&id), b["bindingToken"].as_str());
    assert_eq!((peer.status, peer.reason_code), ("idle", None));
    let after_s8 = *ra.borrow();
    fs::write(rig.root.join("event-once"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::try_join!(ra.changed(), rb.changed()).unwrap();
    })
    .await
    .expect("仅模式变化也应同时通知两张卡");
    assert_eq!(*ra.borrow_and_update(), after_s8 + 1);
    assert_eq!(*rb.borrow_and_update(), start_b + 1);
    let next = rig.view().await;
    assert_eq!(next["messages"], a["messages"]);
    let (status, peer) = get_json(
        &rig.app,
        &format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={id}"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(peer["messages"], b["messages"]);
    assert_eq!(
        stage_state(&next, "S8"),
        ("ok".into(), Some("agent_configured".into()))
    );
    assert_eq!(stage_state(&peer, "S8"), ("idle".into(), None));
    assert!(!ra.has_changed().unwrap());
    assert!(!rb.has_changed().unwrap());
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f1_upload_location() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(false, true).await;
    let (a, id, b) = rig.shared_views().await;
    fs::write(rig.root.join("alias-swap"), "").unwrap();
    let (status, reply) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "test.txt",
        b"data",
        a["bindingToken"].as_str().unwrap(),
        a["capabilityRevision"].as_str().unwrap(),
    )
    .await;
    assert!(!status.is_success(), "{reply}");
    assert!(reply["objectId"].is_null());
    assert_eq!(rig.writes(), 0);
    fs::remove_file(rig.root.join("alias-swap")).unwrap();
    rig.assert_b_revision_changed(&id, &b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f2_stop_retarget() {
    stop_location_conflict(StopLocation::Retarget).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f2_cold_queue_location() {
    check_queue_change(true, QueueChange::ColdLocation).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f2_reinstall_queue_location() {
    check_queue_change(true, QueueChange::ReinstallLocation).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f2_subscription_lock() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(mut rig) = fix1_rig().await else {
        return;
    };
    fs::write(rig.root.join("idle-watch"), "").unwrap();
    let (a, id, b) = rig.shared_views().await;
    let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
    let (_rx, pin) = rig
        .hub
        .windows_readonly_watch(&session, a["bindingToken"].as_str().unwrap())
        .unwrap();
    until(|| rig.root.join("watch-read").exists()).await;
    rig.view().await;
    let (first, other) = fixture_ports(&rig.root);
    rig.a.reconnect(&rig.root, other).await;
    fs::write(rig.root.join("hold-peer-conflict"), "").unwrap();
    let hub = rig.hub.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let check = std::thread::spawn(move || {
        tx.send(hub.windows_subscription_state(&pin)).unwrap();
    });
    until(|| rig.root.join("peer-conflict").exists()).await;
    // 内核取样已结束，再持锁放行冲突处理，排除 libproc 耗时干扰。
    let observed = {
        let _lock = rig.hub.inner_state_lock_for_settlement();
        fs::remove_file(rig.root.join("hold-peer-conflict")).unwrap();
        rx.recv_timeout(Duration::from_millis(120))
    };
    check.join().unwrap();
    assert!(
        matches!(
            observed,
            Ok(crate::services::opencode_native::WindowsSubscriptionState::Invalid)
        ),
        "明确换端不能阻塞等待投影锁"
    );
    rig.a.reconnect(&rig.root, first).await;
    rig.assert_b_revision_changed(&id, &b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f2_stop_missing_directory() {
    stop_location_conflict(StopLocation::Missing).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f2_seal_retarget() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(false, true).await;
    let (a, id, b) = rig.shared_views().await;
    fs::write(rig.root.join("hold"), "").unwrap();
    let pending = rig.send(&a, "act_seal_retarget");
    until(|| rig.root.join("entered").exists() || pending.is_finished()).await;
    assert!(rig.root.join("entered").exists());
    fs::create_dir(rig.root.join("new-project")).unwrap();
    let project = rig.root.join("project");
    fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(rig.root.join("new-project"), &project).unwrap();
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (_, reply) = pending.await.unwrap();
    assert_eq!(rig.writes(), 0, "{reply}");
    assert_ne!(reply["state"], "confirmed");
    fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(rig.root.join("real-project"), &project).unwrap();
    rig.assert_b_revision_changed(&id, &b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f2_read_pinned_location() {
    read_location_change(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f2_read_sse_location() {
    read_location_change(true).await;
}

async fn read_location_change(watch: bool) {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(false, true).await;
    let (a, id, b) = rig.shared_views().await;
    let token = a["bindingToken"].as_str().unwrap();
    if watch {
        let session = make_session(SID, &rig.root.join("project"), rig.a.pid);
        fs::write(rig.root.join("idle-watch"), "").unwrap();
        let (mut rx, pin) = rig.hub.windows_readonly_watch(&session, token).unwrap();
        until(|| rig.root.join("watch-read").exists()).await;
        rig.view().await;
        rx.borrow_and_update();
        fs::remove_file(rig.root.join("watch-read")).unwrap();
        fs::write(rig.root.join("alias-swap"), "").unwrap();
        fs::write(rig.root.join("event-once"), "").unwrap();
        until(|| rig.root.join("watch-read").exists()).await;
        let closed = tokio::time::timeout(Duration::from_secs(3), rx.changed()).await;
        assert!(
            matches!(closed, Ok(Err(_))),
            "The old subscription must close without receiving data from another location: {closed:?}"
        );
        assert!(!rig.hub.windows_subscription_current(&pin));
    } else {
        fs::write(rig.root.join("alias-swap"), "").unwrap();
        let (status, body) = rig.pinned(token).await;
        assert!(!status.is_success(), "{body}");
        assert!(body["messages"].is_null());
    }
    fs::remove_file(rig.root.join("alias-swap")).unwrap();
    rig.assert_b_revision_changed(&id, &b).await;
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f3_pinned_old_location() {
    stale_window_read(false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f3_sse_old_location() {
    stale_window_read(true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f3_sse_old_project() {
    stale_window_read(true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f3_pinned_old_project() {
    stale_window_read(false, true).await;
}

async fn stale_window_read(watch: bool, project_changed: bool) {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(false, true).await;
    let (original, id, before) = rig.shared_views().await;
    let link = rig.root.join("project");
    if project_changed {
        fs::write(rig.root.join("different-project"), "").unwrap();
    } else {
        fs::create_dir(rig.root.join("temporary")).unwrap();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(rig.root.join("temporary"), &link).unwrap();
    }
    let stale = rig.view().await;
    assert_ne!(stale["bindingToken"], original["bindingToken"]);
    if project_changed {
        fs::remove_file(rig.root.join("different-project")).unwrap();
    } else {
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(rig.root.join("real-project"), &link).unwrap();
    }
    let path = format!("/m/api/v1/opencode/view?session_id={SID}&windowIdentity={id}");
    let (status, fresh) = get_json(&rig.app, &path).await;
    assert_eq!(status, 200, "{fresh}");
    assert_eq!(
        fresh["operationDecisions"]["send"]["allowed"], true,
        "{fresh}"
    );
    assert_ne!(before["capabilityRevision"], fresh["capabilityRevision"]);
    let token = stale["bindingToken"].as_str().unwrap();
    let session = make_session(SID, &link, rig.a.pid);
    if watch {
        fs::write(rig.root.join("idle-watch"), "").unwrap();
        let (mut rx, pin) = rig.hub.windows_readonly_watch(&session, token).unwrap();
        fs::write(rig.root.join("event-once"), "").unwrap();
        let closed = tokio::time::timeout(Duration::from_secs(5), rx.changed()).await;
        assert!(
            matches!(closed, Ok(Err(_))),
            "The old subscription must report closure: {closed:?}"
        );
        assert!(!rig.hub.windows_subscription_current(&pin));
    } else {
        let (status, body) = rig.pinned(token).await;
        assert!(!status.is_success(), "{body}");
        assert!(body["messages"].is_null());
    }
    assert!(
        rig.hub.windows_readonly_watch(&session, token).is_err(),
        "旧 A 槽不能继续订阅"
    );
    let (status, again) = get_json(&rig.app, &path).await;
    assert_eq!(status, 200);
    assert_eq!(
        fresh["capabilityRevision"], again["capabilityRevision"],
        "旧 A 的冲突不能撤销 B 新修订"
    );
    let body = send_payload(
        "act_fresh_b",
        SID,
        fresh["bindingToken"].as_str().unwrap(),
        "fresh B",
        "queue",
        vec![],
    );
    let (status, receipt) = post_action(
        &rig.app,
        Some(&id),
        body,
        fresh["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["state"], "confirmed", "{receipt}");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_shared_session_d2f3_same_members_new_messages() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(false, true).await;
    let (a, id, b) = rig.shared_views().await;
    fs::write(
        rig.root.join("sent"),
        json!({"id":"msg_refresh","type":"user","text":"changed","time":{"created":100}})
            .to_string(),
    )
    .unwrap();
    let current = rig.view().await;
    assert_ne!(a["messages"], current["messages"]);
    assert_eq!(a["capabilityRevision"], current["capabilityRevision"]);
    fs::write(rig.root.join("alias-swap"), "").unwrap();
    let (status, body) = rig.pinned(a["bindingToken"].as_str().unwrap()).await;
    assert!(!status.is_success(), "{body}");
    assert!(body["messages"].is_null());
    fs::remove_file(rig.root.join("alias-swap")).unwrap();
    rig.assert_b_revision_changed(&id, &b).await;
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_stop_after_claim_before_post() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    for time in [
        json!({}),
        json!({"idle":50}),
        json!({"busy":200,"idle":201}),
        json!({"idle":100}),
    ] {
        let rig = Rig::setup(true).await;
        fs::write(rig.root.join("busy"), "100").unwrap();
        let view = rig.view().await;
        let app = rig.app.clone();
        let id = rig.id.clone();
        let post = tokio::spawn(async move {
            post_action(&app,Some(&id),json!({"actionId":"act_joint_stop","sessionId":SID,"bindingToken":view["bindingToken"],"operation":{"kind":"stop_session"}}),view["capabilityRevision"].as_str(),view["objectRevision"].as_str(),None).await
        });
        tokio::time::timeout(Duration::from_secs(10), rig.hold.started.notified())
            .await
            .unwrap();
        fs::write(rig.root.join("bad-time"), time.to_string()).unwrap();
        fs::write(rig.root.join("idle"), "").unwrap();
        rig.hold.release.store(true, Ordering::SeqCst);
        let (_, reply) = post.await.unwrap();
        assert_eq!(rig.writes(), 0, "{reply}");
        let expected_reason = if time["busy"] == 200 {
            "round_changed"
        } else if time["idle"] == 100 {
            "already_idle"
        } else {
            "readback_failed"
        };
        assert_eq!(reply["reasonCode"], expected_reason, "{time} {reply}");
        assert_eq!(
            reply["state"],
            if time["idle"] == 100 {
                "settled"
            } else {
                "unconfirmed"
            },
            "{time} {reply}"
        );
        rig.hub.stop_bridge().await;
    }
}

async fn joint8_live_scope(change: &str) {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let rig = Rig::setup_location(false, true).await;
    let (a, id, b) = rig.shared_views().await;
    fs::write(rig.root.join("late-change"), change).unwrap();
    let (_, reply) = rig.send(&a, "act_joint_live").await.unwrap();
    assert!(rig.root.join("late-observed").exists(), "{reply}");
    assert_eq!(rig.writes(), 0, "{change} {reply}");
    if change == "directory" {
        fs::remove_file(rig.root.join("project")).unwrap();
        std::os::unix::fs::symlink(rig.root.join("real-project"), rig.root.join("project"))
            .unwrap();
    }
    rig.assert_b_revision_changed(&id, &b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_project() {
    joint8_live_scope("project").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_location() {
    joint8_live_scope("location").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_directory() {
    joint8_live_scope("directory").await;
}

async fn joint8_rules(style: &str) {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("pending"), "").unwrap();
    fs::write(rig.root.join("resolved"), "always").unwrap();
    if style == "bare" {
        fs::write(rig.root.join("bad-rules"), style).unwrap();
    }
    if matches!(style, "empty" | "blank") {
        fs::write(rig.root.join("empty-save"), style).unwrap();
    }
    let view = rig.view().await;
    let item = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "perm-scope")
        .unwrap();
    if style == "wrapped" {
        fs::write(rig.root.join("bad-rules"), style).unwrap();
    }
    if style == "sealed" {
        fs::write(rig.root.join("late-change"), "rules").unwrap();
    }
    let body = json!({
        "actionId":"act_joint_rules","sessionId":SID,"bindingToken":view["bindingToken"],
        "operation":{"kind":"decide","requestId":item["id"],"contextToken":item["context_token"],"decision":"always"}
    });
    let (_, reply) = post_action(
        &rig.app,
        Some(&rig.id),
        body,
        view["capabilityRevision"].as_str(),
        item["objectRevision"].as_str(),
        None,
    )
    .await;
    assert_eq!(rig.writes(), 0, "{style} {reply}");
    if style == "sealed" {
        assert!(rig.root.join("rules-observed").exists());
        return;
    }
    let fresh = rig.view().await;
    assert_eq!(
        fresh["operationDecisions"]["permission_always"]["allowed"],
        matches!(style, "empty" | "blank")
    );
    let updated = fresh["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "perm-scope")
        .unwrap();
    assert_eq!(updated["decisions"], json!(["once", "reject"]));
    if style == "wrapped" {
        assert!(fresh["revision"].as_u64() > view["revision"].as_u64());
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_new_page() {
    joint8_rules("bare").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_old_page() {
    joint8_rules("wrapped").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_sealed_rules() {
    joint8_rules("sealed").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_empty_save() {
    joint8_rules("empty").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_joint8_blank_save() {
    joint8_rules("blank").await;
}

#[path = "macos_queue_tests.rs"]
mod queue;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_mode_first_send() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = fix1_rig().await else { return };
    fs::write(rig.root.join("first-mode"), "").unwrap();
    let (empty, _, _) = rig.shared_views().await;
    assert_eq!(empty["runtimeState"], "idle");
    let body = json!({"actionId":"act_set_initial","sessionId":SID,"bindingToken":empty["bindingToken"],"operation":{"kind":"set_agent","agent":"plan"}});
    let (status, r) = post_action(
        &rig.app,
        Some(&rig.id),
        body,
        empty["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["reasonCode"], "agent_configured");
    let configured = rig.view().await;
    assert_eq!(configured["runtimeState"], "idle");
    assert_ne!(
        empty["capabilityRevision"],
        configured["capabilityRevision"]
    );
    let (status, r) = rig.send(&configured, "act_first_real").await.unwrap();
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["state"], "confirmed", "{r}");
    assert_eq!(rig.writes(), 2);
}

async fn configured_rig() -> Option<Rig> {
    let rig = fix1_rig().await?;
    fs::write(rig.root.join("first-mode"), "").unwrap();
    fs::write(rig.root.join("payload"), "").unwrap();
    Some(rig)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_mode_pages() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    for bad in [
        "failed",
        "next",
        "cycle",
        "overlap",
        "truncated",
        "blank",
        "scalar",
        "missing",
        "changed",
    ] {
        fs::write(rig.root.join("first-mode"), bad).unwrap();
        let v = rig.view().await;
        assert_ne!(v["runtimeState"], "idle", "{bad}");
    }
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_mode_aba() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    let old = rig.view().await;
    assert_eq!(old["runtimeState"], "idle");
    fs::write(rig.root.join("first-mode"), "aba").unwrap();
    let (status, r) = rig.send(&old, "act_aba_stale").await.unwrap();
    assert_eq!(status, 409, "{r}");
    assert_eq!(r["reasonCode"], "OC_BINDING_STALE");
    assert_eq!(rig.writes(), 0);
    let fresh = rig.view().await;
    assert_ne!(fresh["capabilityRevision"], old["capabilityRevision"]);
    assert_eq!(fresh["runtimeState"], "idle");
    let (status, r) = rig.send(&fresh, "act_aba_fresh").await.unwrap();
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["state"], "confirmed", "{r}");
    assert_eq!(rig.writes(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_mode_sealed_busy() {
    let _guard = opencode_observation::window_scope_test_lock();
    if let Some(rig) = configured_rig().await {
        fix1_seal(&rig, true).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_mode_sealed_change() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    let v = rig.view().await;
    fs::write(rig.root.join("hold"), "").unwrap();
    let posted = rig.send(&v, "act_initial_late");
    until(|| rig.root.join("entered").exists()).await;
    fs::write(rig.root.join("first-mode"), "aba").unwrap();
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (_, r) = posted.await.unwrap();
    assert_ne!(r["state"], "confirmed");
    assert_eq!(rig.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_initial_mode_restrictions() {
    let _guard = opencode_observation::window_scope_test_lock();
    let Some(rig) = configured_rig().await else {
        return;
    };
    let configured = rig.view().await;
    assert_eq!(configured["initialModeOnly"], true);
    assert_eq!(configured["operationDecisions"]["send"]["allowed"], true);
    assert_eq!(
        configured["operationDecisions"]["set_agent"]["allowed"],
        true
    );
    assert_eq!(
        configured["operationDecisions"]["rebind_outbox"]["allowed"],
        false
    );
    let body = json!({"actionId":"act_set_again","sessionId":SID,"bindingToken":configured["bindingToken"],"operation":{"kind":"set_agent","agent":"plan"}});
    let (status, r) = post_action(
        &rig.app,
        Some(&rig.id),
        body,
        configured["capabilityRevision"].as_str(),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["reasonCode"], "agent_configured");
    assert_eq!(rig.writes(), 1);
}

#[path = "initial_mode_tests.rs"]
mod initial_mode_tests;

#[path = "retract_discovery_tests.rs"]
mod retract_discovery_tests;

#[path = "macos_window_files_tests.rs"]
mod file_delivery;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_owned_pending_after_exit() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(false).await;
    let view = rig.view().await;
    fs::write(rig.root.join("hold"), "").unwrap();
    let posted = rig.send(&view, "act_owned_pending");
    until(|| rig.root.join("entered").exists() || posted.is_finished()).await;
    rig.overlap().await;
    fs::remove_file(rig.root.join("hold")).unwrap();
    let (_, body) = posted.await.unwrap();
    assert_eq!(body["state"], "queued", "{body}");
    rig.a.close();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let url = format!("/m/api/v1/opencode/outbox/owned-pending?expected_host_id={HOST_ID}");
    let (status, list) = get_json(&rig.app, &url).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["items"][0]["actionId"], "act_owned_pending", "{list}");
    rig.b.close();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    assert_eq!(get_json(&rig.app, &url).await.1, list);
    let id = "act_owned_pending";
    let request = json!({"actionId":id,"expectedHostId":HOST_ID,"rowRevision":list["items"][0]["rowRevision"],"confirmAttachments":false});
    let post = |body: Value, cookie: &str| {
        let req = Request::builder()
            .method("POST")
            .uri("/m/api/v1/opencode/outbox/withdraw-owned")
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        rig.app.clone().oneshot(req)
    };
    let mut wrong = request.clone();
    wrong["rowRevision"] = json!("other");
    assert_ne!(post(wrong, COOKIE).await.unwrap().status(), 200);
    let mut wrong = request.clone();
    wrong["expectedHostId"] = json!("other");
    assert_ne!(post(wrong, COOKIE).await.unwrap().status(), 200);
    rig.hub.store().with(|c| {
        persist_device(
            c,
            &NewDevice {
                id: "dev-e1-other".into(),
                name: "other".into(),
                ua: "other-browser".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap()
    });
    assert_ne!(
        post(request.clone(), INBOX_OTHER_COOKIE)
            .await
            .unwrap()
            .status(),
        200
    );
    let lock = rig.hub.action_permit(id).try_lock_owned().unwrap();
    assert_ne!(post(request.clone(), COOKIE).await.unwrap().status(), 200);
    drop(lock);
    let sql = |sql: &str| rig.hub.store().with(|c| c.execute_batch(sql).unwrap());
    sql("UPDATE opencode_native_actions SET dispatch_epoch='claimed' WHERE action_id='act_owned_pending'");
    assert_ne!(post(request.clone(), COOKIE).await.unwrap().status(), 200);
    sql("UPDATE opencode_native_actions SET dispatch_epoch=NULL WHERE action_id='act_owned_pending';
        UPDATE opencode_outbox SET frozen_route_version=frozen_route_version+1 WHERE action_id='act_owned_pending'");
    assert_eq!(get_json(&rig.app, &url).await.1, json!({"items":[]}));
    sql("UPDATE opencode_outbox SET frozen_route_version=frozen_route_version-1 WHERE action_id='act_owned_pending';
        CREATE TEMP TRIGGER block_audit BEFORE INSERT ON write_audit BEGIN SELECT RAISE(IGNORE); END;");
    assert_ne!(post(request.clone(), COOKIE).await.unwrap().status(), 200);
    sql("DROP TRIGGER block_audit");
    assert_eq!(get_json(&rig.app, &url).await.1, list);
    let resp = post(request.clone(), COOKIE).await.unwrap();
    assert_eq!(resp.status(), 200);
    let receipt: Value = serde_json::from_str(&body_str(resp).await).unwrap();
    assert_eq!(
        receipt,
        json!({"actionId":id,"state":"not_sent","reasonCode":"outbox_retracted","draftText":"local fixture"})
    );
    assert_ne!(post(request, COOKIE).await.unwrap().status(), 200);
    assert_eq!(get_json(&rig.app, &url).await.1, json!({"items":[]}));
    rig.hub.store().with(|c|{
        assert_eq!(c.query_row("SELECT count(*) FROM write_audit WHERE action='withdraw_owned' AND result='outbox_retracted'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        crate::remote::pairing::revoke_device(c,DEV_ID).unwrap();
    });
    assert_ne!(get_json(&rig.app, &url).await.0, 200);
    assert_eq!(rig.writes(), 0);
    rig.hub.stop_bridge().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_owned_pending_busy_attachment() {
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        service(root.into()).await;
        return;
    }
    let _guard = opencode_observation::window_scope_test_lock();
    let mut rig = Rig::setup(false).await;
    fs::write(rig.root.join("busy"), "100").unwrap();
    fs::write(
        rig.root.join("sent"),
        json!({"id":"msg_busy","type":"user","text":"busy","time":{"created":100}}).to_string(),
    )
    .unwrap();
    let view = rig.view().await;
    let token = view["bindingToken"].as_str().unwrap();
    let cap = view["capabilityRevision"].as_str().unwrap();
    let (status, object) = upload_native_attachment(
        &rig.app,
        SID,
        Some(&rig.id),
        "pixel.png",
        TINY_PNG,
        token,
        cap,
    )
    .await;
    assert_eq!(status, 200, "{object}");
    let id = "act_owned_attachment";
    let body = send_payload(
        id,
        SID,
        token,
        "attachment fixture",
        "queue",
        vec![object["objectId"].as_str().unwrap().into()],
    );
    let (_, receipt) = post_action(&rig.app, Some(&rig.id), body, Some(cap), None, None).await;
    assert_eq!(receipt["state"], "queued", "{receipt}");
    rig.a.close();
    rig.b.close();
    opencode_observation::collect_once_in_for_tests(&rig.root).await;
    let url = format!("/m/api/v1/opencode/outbox/owned-pending?expected_host_id={HOST_ID}");
    let (_, list) = get_json(&rig.app, &url).await;
    let item = &list["items"][0];
    assert_eq!(item["attachmentCount"], 1, "{list}");
    assert_eq!(item.as_object().unwrap().len(), 5);
    assert!(!list.to_string().contains("attachment fixture"));
    assert!(!list
        .to_string()
        .contains(object["objectId"].as_str().unwrap()));
    for confirmed in [false, true] {
        let req=Request::builder().method("POST").uri("/m/api/v1/opencode/outbox/withdraw-owned")
            .header("cookie",COOKIE).header("content-type","application/json")
            .body(Body::from(json!({"actionId":id,"expectedHostId":HOST_ID,"rowRevision":item["rowRevision"],"confirmAttachments":confirmed}).to_string())).unwrap();
        let resp = rig.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status() == 200, confirmed);
        if confirmed {
            let receipt: Value = serde_json::from_str(&body_str(resp).await).unwrap();
            assert_eq!(receipt["draftText"], "attachment fixture");
        }
    }
    assert_eq!(rig.writes(), 0);
    rig.hub.stop_bridge().await;
}
