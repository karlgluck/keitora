use std::sync::atomic::AtomicBool;

use super::*;
use crate::test_util::wait_until;

const WAIT: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(2);

fn session_id(n: u32) -> String {
    format!("session:00000000-0000-7000-8000-{n:012x}")
}

fn block_id(n: u32) -> String {
    format!("block:00000000-0000-7000-8000-{n:012x}")
}

fn api_error(code: &str) -> ControlError {
    ControlError::Api(keitora_rex::ApiError {
        code: code.to_owned(),
        message: "scripted".to_owned(),
        status: 400,
    })
}

struct FakeSession {
    id: String,
    label: String,
    block: Option<String>,
    options: Value,
    process: Value,
    status: Value,
    written: Vec<String>,
    content: String,
}

#[derive(Default)]
struct FakeState {
    sessions: Vec<FakeSession>,
    /// What the one connection is attached to.
    attached: HashSet<String>,
    /// Every call's method, in order.
    calls: Vec<String>,
    next: u32,
    /// No server answers.
    down: bool,
    connects: u32,
    /// The next create is carried out and its answer lost with the connection.
    lose_create: bool,
    /// The answer of each create, by its idempotency key.
    keyed: HashMap<String, Value>,
    /// How long a write takes to be answered.
    write_wait: Duration,
    /// What `server.status` names as this run of the server, when it names one.
    instance: Option<String>,
}

/// A rex server in memory: sessions with one terminal each, and a connection that must attach
/// to a session before it calls into it.
#[derive(Default)]
struct Fake {
    st: Mutex<FakeState>,
    /// The connection ended.
    closed: AtomicBool,
    /// Whether the connection brings events ([`Fake::hearing`]).
    hears: bool,
    /// Where the host listens, once it does.
    listener: Mutex<Option<mpsc::Sender<ClientEvent>>>,
    /// Run once, after the next list of sessions is made up and before it is answered.
    after_list: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Fake {
    /// A session labelled `label`, as another client would have made it.
    fn add(&self, label: &str) -> HostPane {
        let mut st = lock(&self.st);
        st.next += 1;
        let (id, block) = (session_id(st.next), block_id(st.next));
        st.sessions.push(FakeSession {
            id: id.clone(),
            label: label.to_owned(),
            block: Some(block.clone()),
            options: Value::Null,
            process: json!({"child": {"pid": 10, "name": "cmd.exe"}}),
            status: json!({"records": []}),
            written: Vec::new(),
            content: String::new(),
        });
        RexHost::pane(&id, &block).unwrap()
    }

    fn with<T>(&self, pane: &HostPane, f: impl FnOnce(&mut FakeSession) -> T) -> T {
        let rex = RexPane::parse(&pane.pane_id).unwrap();
        let mut st = lock(&self.st);
        let s = st.sessions.iter_mut().find(|s| s.id == rex.session());
        f(s.expect("the session is there"))
    }

    fn labels(&self) -> Vec<String> {
        let st = lock(&self.st);
        st.sessions.iter().map(|s| s.label.clone()).collect()
    }

    fn calls(&self) -> Vec<String> {
        lock(&self.st).calls.clone()
    }

    /// The connection drops and a new one, attached to nothing, takes its place.
    fn reconnect(&self) {
        lock(&self.st).attached.clear();
        self.send(ClientEvent::Connected);
    }

    /// A server whose connection brings events.
    fn hearing() -> Arc<Fake> {
        Arc::new(Fake {
            hears: true,
            ..Fake::default()
        })
    }

    fn send(&self, event: ClientEvent) {
        if let Some(tx) = lock(&self.listener).as_ref() {
            let _ = tx.send(event);
        }
    }

    /// The server's event `kind` about `pane`'s session, carrying `more`.
    fn event(&self, kind: &str, pane: &HostPane, more: Value) {
        let rex = RexPane::parse(&pane.pane_id).unwrap();
        let mut payload = json!({"session_id": rex.session()});
        if let (Some(to), Some(from)) = (payload.as_object_mut(), more.as_object()) {
            to.extend(from.clone());
        }
        self.send(ClientEvent::Event(keitora_rex::ControlEvent {
            seq: 1,
            kind: kind.to_owned(),
            payload,
        }));
    }

    /// The event `name` of `pane`'s terminal, as an attached connection gets it.
    fn terminal_event(&self, pane: &HostPane, name: &str) {
        let block = json!({"block_id": pane.terminal_id, "creator_name": "com.superlogical.terminal",
            "name": name, "payload": {}});
        let inner = json!({"type": "block_event", "payload": block});
        self.event("session_event", pane, json!({"event": inner}));
    }

    /// The calls made since the last look, the list of sessions aside.
    fn take_calls(&self) -> Vec<String> {
        let all = std::mem::take(&mut lock(&self.st).calls);
        all.into_iter().filter(|c| c != "session.list").collect()
    }
}

impl RexApi for Fake {
    fn connect(&self) -> Result<u32, ControlError> {
        let mut st = lock(&self.st);
        st.connects += 1;
        if st.down {
            return Err(ControlError::Io("no server".into()));
        }
        self.closed.store(false, Ordering::SeqCst);
        Ok(31)
    }

    fn call(&self, method: &str, payload: Value) -> Result<Value, ControlError> {
        let mut st = lock(&self.st);
        if st.down {
            return Err(ControlError::Io("no server".into()));
        }
        st.calls.push(method.to_owned());
        match method {
            "server.status" => {
                return Ok(match &st.instance {
                    Some(id) => json!({"pid": 4242, "instance_id": id}),
                    None => json!({"pid": 4242}),
                })
            }
            "session.list" => {
                let all: Vec<Value> = st
                    .sessions
                    .iter()
                    .map(|s| json!({"session_id": s.id, "label": s.label}))
                    .collect();
                drop(st);
                if let Some(then) = lock(&self.after_list).take() {
                    then();
                }
                return Ok(json!({"sessions": all}));
            }
            "session.create" => {
                let key = payload["idempotency_key"].as_str().unwrap().to_owned();
                assert!(key.len() <= 128, "{key}");
                if let Some(earlier) = st.keyed.get(&key) {
                    return Ok(earlier.clone());
                }
                st.next += 1;
                let (id, block) = (session_id(st.next), block_id(st.next));
                let options = payload
                    .pointer("/initial_windows/0/layout/block/options")
                    .cloned()
                    .unwrap();
                assert_eq!(
                    payload.pointer("/initial_windows/0/layout/block/flavor"),
                    Some(&json!(SHELL_FLAVOR))
                );
                st.sessions.push(FakeSession {
                    id: id.clone(),
                    label: payload["label"].as_str().unwrap().to_owned(),
                    block: Some(block.clone()),
                    options,
                    process: json!({"child": {"pid": 10, "name": "cmd.exe"}}),
                    status: json!({"records": []}),
                    written: Vec::new(),
                    content: String::new(),
                });
                let made = json!({"session_id": id,
                    "initial_windows": [{"window_id": "w", "block_ids": [block], "revision": 1}]});
                st.keyed.insert(key, made.clone());
                if std::mem::take(&mut st.lose_create) {
                    return Err(ControlError::Closed);
                }
                return Ok(made);
            }
            _ => {}
        }
        let id = payload["session_id"].as_str().unwrap().to_owned();
        if !st.sessions.iter().any(|s| s.id == id) {
            return Err(api_error("session_not_found"));
        }
        if method == "session.attach" {
            st.attached.insert(id);
            return Ok(json!({}));
        }
        if !st.attached.contains(&id) {
            return Err(api_error("conflict"));
        }
        let at = st.sessions.iter().position(|s| s.id == id).unwrap();
        match method {
            "session.destroy" => {
                assert_eq!(payload["undoable"], false);
                st.sessions.remove(at);
                return Ok(json!({}));
            }
            "session.list_blocks" => {
                let blocks: Vec<Value> = st.sessions[at]
                    .block
                    .iter()
                    .map(|b| {
                        json!({"block_id": b, "flavor": SHELL_FLAVOR, "label": "",
                        "placement": "placed"})
                    })
                    .collect();
                return Ok(json!({"blocks": blocks}));
            }
            _ => {}
        }
        let write_wait = st.write_wait;
        let s = &mut st.sessions[at];
        if s.block.as_deref() != payload["block_id"].as_str() {
            return Err(api_error("block_not_found"));
        }
        let args = &payload["args"];
        Ok(match method.strip_prefix(TERMINAL).unwrap() {
            "write" => {
                std::thread::sleep(write_wait);
                let data = args["data"].as_str().unwrap();
                s.written.push(data.to_owned());
                json!({"bytes_written": data.len()})
            }
            "process" => s.process.clone(),
            "program_status" => s.status.clone(),
            "format" => {
                assert_eq!(args["format"], "text");
                let part = args["max_bytes"].as_u64().unwrap() as usize;
                match s.content.len() <= part {
                    true => json!({"content": s.content, "eof": true}),
                    false => json!({"content": s.content[..part], "id": 7,
                        "total": s.content.len()}),
                }
            }
            "blob_read" => {
                assert_eq!(args["id"], 7);
                let from = args["offset"].as_u64().unwrap() as usize;
                let to = s
                    .content
                    .len()
                    .min(from + args["max_bytes"].as_u64().unwrap() as usize);
                json!({"id": 7, "data": s.content[from..to], "eof": to == s.content.len()})
            }
            other => panic!("unexpected call: {other}"),
        })
    }

    fn closed_within(&self, wait: Duration) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(wait);
        false
    }

    fn events(&self) -> Option<mpsc::Receiver<ClientEvent>> {
        let (tx, rx) = mpsc::channel();
        *lock(&self.listener) = Some(tx);
        self.hears.then_some(rx)
    }
}

/// A lane folder and an agent CLI in a folder of its own.
struct World {
    _tmp: tempfile::TempDir,
    lane: PathBuf,
    agent: PathBuf,
}

fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    // A canonical Windows path carries the `\\?\` prefix, which no pane path has.
    let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
    let lane = root.join("alpha");
    let bin = root.join("tools");
    std::fs::create_dir_all(&lane).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let agent = bin.join(if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    });
    std::fs::write(&agent, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    World {
        _tmp: tmp,
        lane,
        agent,
    }
}

fn pane_vars() -> Vec<(String, OsString)> {
    vec![("KEITORA_PANE".to_owned(), OsString::from("1"))]
}

fn spec(w: &World, tag: &str) -> RexSpec {
    RexSpec {
        rules: crate::sessions::rules::platform::current(),
        tag: tag.to_owned(),
        earlier_tags: Vec::new(),
        server_mark: None,
        shell: PathBuf::from(if cfg!(windows) {
            r"C:\Windows\System32\cmd.exe"
        } else {
            "/bin/zsh"
        }),
        utf8: true,
        allowed: vec![w.lane.clone()],
        update_home: None,
        forbidden: Vec::new(),
        base_env: Vec::new(),
        pane_vars: pane_vars(),
        cli_dir: None,
    }
}

fn quick() -> RexTuning {
    RexTuning {
        poll: TICK,
        retries: 2,
        retry_wait: TICK,
        launch_grace: Duration::from_secs(600),
        enter_gap: Duration::ZERO,
        refresh: Duration::from_secs(600),
    }
}

fn host_of(fake: &Arc<Fake>, spec: RexSpec) -> RexHost {
    RexHost::with_api(fake.clone(), spec, None, quick()).unwrap()
}

fn host(fake: &Arc<Fake>, w: &World) -> RexHost {
    host_of(fake, spec(w, "t1"))
}

#[test]
fn a_home_tag_follows_the_folders_text_alone() {
    let a = path_tag(Path::new("C:/Users/x/AppData/Local/keitora"));
    assert_eq!(a, path_tag(Path::new(r"c:\users\X\appdata\local\Keitora\")));
    assert_ne!(a, home_tag(Path::new("D:/scratch/home/keitora")));
    assert!(tag_ok(&a), "{a}");
    assert_eq!(a.len(), 17);
}

// A home's tag is made once at random, kept in its folder, and the same on every later run;
// two homes get different ones even in folders of the same name.
#[test]
fn a_homes_tag_is_made_once_and_kept_in_its_folder() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let home = |root: &Path| root.join("keitora");
    let first = home_tag(&home(a.path()));
    assert!(tag_ok(&first), "{first}");
    assert!(first.starts_with('r') && first.len() == 25, "{first}");
    assert_eq!(home_tag(&home(a.path())), first);
    let kept = std::fs::read_to_string(home(a.path()).join(HOME_ID_FILE)).unwrap();
    assert_eq!(kept, first);
    assert_ne!(home_tag(&home(b.path())), first);
    assert_ne!(first, path_tag(&home(a.path())));
}

// A file that holds no tag is not believed, and is left as it is: the folder's own tag
// stands in, the same on every run.
#[test]
fn a_spoiled_tag_file_falls_back_to_the_folders_tag() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(HOME_ID_FILE), "not a tag\n../x").unwrap();
    assert_eq!(home_tag(dir.path()), path_tag(dir.path()));
    assert_eq!(home_tag(dir.path()), path_tag(dir.path()));
}

// A tag file with nothing in it is a write that never finished: it is filled, and the tag
// is then the same on every run. No part file is left beside it.
#[test]
fn an_empty_tag_file_is_filled_once() {
    for left in ["", "\r\n  "] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(HOME_ID_FILE), left).unwrap();
        let tag = home_tag(dir.path());
        assert!(tag.starts_with('r') && tag.len() == 25, "{tag}");
        assert_ne!(tag, path_tag(dir.path()));
        assert_eq!(home_tag(dir.path()), tag);
        let kept = std::fs::read_to_string(dir.path().join(HOME_ID_FILE)).unwrap();
        assert_eq!(kept, tag);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [HOME_ID_FILE], "{names:?}");
    }
}

// A home whose tag file was spoiled runs under its folder's tag, which is also the tag an
// earlier version gave it: the sessions that version made are still listed and ended, and
// the ones made under the lost tag are no home's, so nothing here touches them.
#[test]
fn a_home_with_a_spoiled_tag_file_keeps_the_earlier_sessions_and_leaves_the_lost_ones() {
    let dir = tempfile::tempdir().unwrap();
    let lost = home_tag(dir.path());
    std::fs::write(dir.path().join(HOME_ID_FILE), "not a tag\n../x").unwrap();
    let (now, earlier) = (home_tag(dir.path()), path_tag(dir.path()));
    assert_eq!(now, earlier);

    let (fake, w) = (Arc::new(Fake::default()), world());
    let old = fake.add(&format!("keitora/{earlier}/alpha"));
    let orphan = fake.add(&format!("keitora/{lost}/alpha"));
    let mut spec = spec(&w, &now);
    // What a home is given: its tag, and the folder's as the earlier one.
    spec.earlier_tags = vec![earlier.clone()];
    let host = host_of(&fake, spec);
    assert_eq!(host.start().unwrap().how, HostStart::Adopted);
    assert_eq!(host.list().unwrap(), std::slice::from_ref(&old));
    assert!(host.close(&orphan).is_err(), "not this home's to end");
    host.stop().unwrap();
    assert_eq!(fake.labels(), [format!("keitora/{lost}/alpha")]);
}

// Sessions an earlier version labelled with the folder's tag are still this home's: listed,
// adopted and ended with it. New ones get the home's own tag, and another home's are left.
#[test]
fn sessions_under_the_earlier_tag_are_still_the_homes() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let old = fake.add("keitora/hold/alpha");
    let other = fake.add("keitora/other/alpha");
    let mut spec = spec(&w, "t1");
    spec.earlier_tags = vec!["hold".into()];
    let host = host_of(&fake, spec);
    assert_eq!(host.start().unwrap().how, HostStart::Adopted);
    assert_eq!(host.list().unwrap(), std::slice::from_ref(&old));
    assert_eq!(
        host.adopt(&[old.clone(), other.clone()]).unwrap(),
        std::slice::from_ref(&old)
    );
    let new = host.create(&w.lane, &pane_vars(), None).unwrap();
    assert!(fake.labels().contains(&"keitora/t1/alpha".to_owned()));
    assert!(host.close(&other).is_err());
    host.stop().unwrap();
    assert_eq!(fake.labels(), ["keitora/other/alpha"]);
    let _ = new;
}

// A folder on another machine is an absolute path in either system's form, and nothing else.
#[test]
fn a_remote_folder_is_an_absolute_path_in_either_form() {
    for ok in [
        "/home/me/proj",
        "C:/repos/proj",
        "D:\\repos\\proj",
        "\\\\srv\\share\\a",
    ] {
        assert!(remote_folder_ok(ok), "{ok}");
    }
    for bad in [
        "",
        "proj",
        "~/proj",
        "/home/me/../x",
        "C:proj",
        "/a\nb",
        "./a",
    ] {
        assert!(!remote_folder_ok(bad), "{bad:?}");
    }
    assert_eq!(remote_folder_name("/home/me/proj/"), "proj");
    assert_eq!(remote_folder_name("D:\\repos\\proj"), "proj");
    assert_eq!(remote_folder_name("/"), "");
}

// Only a folder the host says is absent, or a file, refuses a create.
#[test]
fn only_an_absent_folder_or_a_file_refuses_a_remote_create() {
    let missing = folder_refusal("/home/me/proj", "missing").unwrap();
    assert!(missing.contains("/home/me/proj") && missing.contains("does not exist"));
    assert!(folder_refusal("/home/me/proj", "not_dir")
        .unwrap()
        .contains("a file"));
    for other in ["ok", "denied", "partial", ""] {
        assert_eq!(folder_refusal("/home/me/proj", other), None, "{other}");
    }
}

// A host of this machine's own makes no remote pane.
#[test]
fn a_local_host_makes_no_remote_pane() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let made = host.create_remote("/home/me/proj", CliKind::Claude);
    assert!(matches!(made, Err(HostError::Refused(_))), "{made:?}");
    assert!(fake.calls().is_empty());
}

#[test]
fn only_plain_tags_stand_in_a_label() {
    for good in ["t1", "ktest-12_a.b", "h0123456789abcdef"] {
        assert!(tag_ok(good), "{good}");
    }
    for bad in ["", "a/b", "a b", "é", &"x".repeat(41)] {
        assert!(!tag_ok(bad), "{bad}");
    }
    let w = world();
    let made = RexHost::with_api(Arc::new(Fake::default()), spec(&w, "a/b"), None, quick());
    assert!(made.is_err());
}

#[test]
fn a_label_is_the_prefix_and_the_folders_name_cut_to_fit() {
    let prefix = label_prefix("t1");
    assert_eq!(prefix, "keitora/t1/");
    assert_eq!(
        session_label(&prefix, Path::new("D:/repos/proj/alpha")),
        "keitora/t1/alpha"
    );
    assert_eq!(session_label(&prefix, Path::new("/")), "keitora/t1/pane");
    let long = session_label(&prefix, &Path::new("D:/repos").join("é".repeat(300)));
    assert_eq!(long.chars().count(), LABEL_MAX);
    assert!(long.starts_with("keitora/t1/éé"));
    assert_eq!(
        session_label(&prefix, Path::new("D:/repos/a\tb")),
        "keitora/t1/a_b"
    );
}

#[test]
fn a_start_connects_and_says_whether_sessions_of_ours_are_there() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    fake.add("keitora/other/alpha");
    fake.add("keitora/t12/alpha");
    fake.add("work");
    let host = host(&fake, &w);
    let status = host.start().unwrap();
    assert!(status.running);
    assert_eq!(status.how, HostStart::Started);
    assert_eq!(status.pid, Some(4242));
    assert_eq!(status.version.as_deref(), Some("rex (API revision 31)"));
    assert_eq!(host.list().unwrap(), []);
    let ours = fake.add("keitora/t1/alpha");
    assert_eq!(host.start().unwrap().how, HostStart::Adopted);
    assert_eq!(host.list().unwrap(), [ours]);
    assert!(host.status().unwrap().running);
}

#[test]
fn no_server_is_down_and_says_how_to_start_one() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    lock(&fake.st).down = true;
    let host = host(&fake, &w);
    match host.start() {
        Err(HostError::Down(why)) => assert!(why.contains("rex server start"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(host.status(), Ok(HostStatus::default()));
    // Nothing to end on a server that isn't there.
    assert_eq!(host.stop(), Ok(()));
    assert!(matches!(host.list(), Err(HostError::Down(_))));
}

#[test]
fn a_create_makes_one_session_with_the_shell_the_folder_and_the_variables() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let mut spec = spec(&w, "t1");
    spec.base_env = vec![
        ("KEITORA_HOME".to_owned(), "D:/scratch/home".to_owned()),
        ("keitora_pane".to_owned(), "0".to_owned()),
        ("=C:".to_owned(), "C:\\".to_owned()),
    ];
    let shell = spec.shell.to_string_lossy().into_owned();
    let host = host_of(&fake, spec);
    let pane = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    assert_eq!(fake.labels(), ["keitora/t1/alpha"]);
    let rex = RexPane::parse(&pane.pane_id).unwrap();
    assert_eq!(pane.terminal_id, rex.block());
    let options = fake.with(&pane, |s| s.options.clone());
    assert_eq!(options["shell"], shell.as_str());
    assert_eq!(options["cwd"], w.lane.to_str().unwrap());
    let agent_dir = w.agent.parent().unwrap().to_str().unwrap();
    assert_eq!(options["path_prepend"], json!([agent_dir]));
    let env = options["env"].as_object().unwrap();
    assert_eq!(env["KEITORA_HOME"], "D:/scratch/home");
    assert_eq!(env[AGENT_MARKER.0], AGENT_MARKER.1);
    // The lane's own `keitora status` names the server it runs on.
    assert_eq!(env["KEITORA_TERMINAL"], "rex");
    assert!(!env.contains_key("=C:"));
    // The pane's own value wins over the home's; names fold as the system folds them.
    if cfg!(windows) {
        assert_eq!(env["keitora_pane"], "1");
        assert_eq!(env.len(), 4);
    } else {
        assert_eq!(env["KEITORA_PANE"], "1");
    }
    // A plain shell carries no agent marker and no folder in front of its PATH.
    let plain = host.create(&w.lane, &pane_vars(), None).unwrap();
    let options = fake.with(&plain, |s| s.options.clone());
    assert!(options.get("path_prepend").is_none());
    assert!(!options["env"]
        .as_object()
        .unwrap()
        .contains_key(AGENT_MARKER.0));
    assert_eq!(host.list().unwrap(), [pane, plain]);
}

#[test]
fn a_create_is_refused_outside_the_lanes_or_with_other_variables() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let elsewhere = w.lane.parent().unwrap().join("tools");
    let refused = |r: Result<HostPane, HostError>| match r {
        Err(HostError::Refused(why)) => why,
        other => panic!("{other:?}"),
    };
    let why = refused(host.create(&elsewhere, &pane_vars(), None));
    assert!(why.contains("not the lane's worktree"), "{why}");
    let extra = [
        ("KEITORA_PANE".to_owned(), OsString::from("1")),
        ("PATH".to_owned(), OsString::from("x")),
    ];
    refused(host.create(&w.lane, &extra, None));
    refused(host.create(&w.lane, &[], None));
    let not_an_agent = w
        .agent
        .with_file_name(if cfg!(windows) { "tool.exe" } else { "tool" });
    std::fs::write(&not_an_agent, "").unwrap();
    refused(host.create(&w.lane, &pane_vars(), Some(&not_an_agent)));
    assert_eq!(fake.labels(), [] as [&str; 0]);
    assert!(!fake.calls().iter().any(|c| c == "session.create"));
}

#[test]
fn an_agent_in_a_forbidden_folder_is_refused() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let mut spec = spec(&w, "t1");
    spec.forbidden = vec![w.agent.parent().unwrap().to_path_buf()];
    let host = host_of(&fake, spec);
    assert!(matches!(
        host.create(&w.lane, &pane_vars(), Some(&w.agent)),
        Err(HostError::Refused(_))
    ));
}

#[test]
fn run_agent_types_the_run_line_and_enter_into_the_pane_made_for_it() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let pane = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    host.run_agent(&pane, &w.agent, AgentArgs::none()).unwrap();
    let line = host
        .rules()
        .run_line(w.agent.to_str().unwrap(), &[])
        .unwrap();
    assert_eq!(
        fake.with(&pane, |s| s.written.clone()),
        [format!("{line}\r")]
    );
    // A plain shell was made for no agent, and another home's pane is not ours.
    let plain = host.create(&w.lane, &pane_vars(), None).unwrap();
    let other = fake.add("keitora/other/alpha");
    for p in [&plain, &other] {
        assert!(matches!(
            host.run_agent(p, &w.agent, AgentArgs::none()),
            Err(HostError::Refused(_))
        ));
        assert_eq!(fake.with(p, |s| s.written.len()), 0);
    }
}

#[test]
fn calls_attach_first_and_again_after_a_new_connection() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    host.send_text(&pane, "one").unwrap();
    host.send_text(&pane, "two").unwrap();
    let attaches = || {
        let calls = fake.calls();
        calls.iter().filter(|c| *c == "session.attach").count()
    };
    assert_eq!(attaches(), 1);
    fake.reconnect();
    host.send_text(&pane, "three").unwrap();
    assert_eq!(attaches(), 2);
    assert_eq!(
        fake.with(&pane, |s| s.written.clone()),
        ["one", "two", "three"]
    );
}

#[test]
fn typed_text_and_keys_keep_the_panes_limits() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    let most = "x".repeat(SEND_TEXT_MAX);
    host.send_text(&pane, &most).unwrap();
    for bad in [
        "",
        "-flag",
        "a\nb",
        "a\x1bb",
        &"x".repeat(SEND_TEXT_MAX + 1),
    ] {
        assert!(
            matches!(host.send_text(&pane, bad), Err(HostError::Refused(_))),
            "{bad:?}"
        );
    }
    for key in [PaneKey::Enter, PaneKey::Escape, PaneKey::CtrlC] {
        host.send_keys(&pane, key).unwrap();
    }
    assert_eq!(
        fake.with(&pane, |s| s.written.clone()),
        [most.as_str(), "\r", "\x1b", "\x03"]
    );
    // Nothing is typed into a session that is not this home's.
    let other = fake.add("work");
    assert!(matches!(
        host.send_text(&other, "hello"),
        Err(HostError::Refused(_))
    ));
    assert!(matches!(
        host.send_keys(&other, PaneKey::CtrlC),
        Err(HostError::Refused(_))
    ));
    assert_eq!(fake.with(&other, |s| s.written.len()), 0);
}

#[test]
fn a_read_gives_the_last_lines_of_a_short_or_a_long_screen() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    fake.with(&pane, |s| s.content = "one\ntwo\nthree\n\n\n".to_owned());
    assert_eq!(host.read(&pane, 2).unwrap(), "two\nthree");
    assert_eq!(host.read(&pane, 50).unwrap(), "one\ntwo\nthree");
    for bad in [0, READ_LINES_MAX + 1] {
        assert!(matches!(host.read(&pane, bad), Err(HostError::Refused(_))));
    }
    // Longer than one part: the rest is read after it.
    let lines: Vec<String> = (0..40_000).map(|n| format!("line {n:06}")).collect();
    fake.with(&pane, |s| s.content = lines.join("\n"));
    assert_eq!(host.read(&pane, 2).unwrap(), "line 039998\nline 039999");
    // Longer than a read fetches: its end, from a whole line on.
    let lines: Vec<String> = (0..200_000).map(|n| format!("line {n:06}")).collect();
    fake.with(&pane, |s| s.content = lines.join("\n"));
    let tail = host.read(&pane, READ_LINES_MAX).unwrap();
    assert_eq!(tail.lines().count(), READ_LINES_MAX as usize);
    assert!(tail.starts_with("line 198000\n"), "{}", &tail[..24]);
    assert!(tail.ends_with("line 199999"));
}

#[test]
fn processes_are_the_shell_and_the_foreground_chain() {
    let process = json!({
        "child": {"pid": 10, "name": "cmd.exe", "path": "C:/Windows/System32/cmd.exe"},
        "foreground": {"pid": 30, "name": "node.exe", "path": "C:/tools/node.exe"},
        "ancestors": [{"pid": 20, "name": "claude.exe", "path": "C:/tools/claude.exe"},
            {"pid": 30}],
    });
    assert_eq!(
        pane_processes(&process),
        PaneProcesses {
            shell_pid: Some(10),
            pids: vec![30, 20],
        }
    );
    assert_eq!(pane_processes(&json!({})), PaneProcesses::default());
    // The host answers from the terminal, and names a process's image from its last answer
    // when the system is not asked.
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    fake.with(&pane, |s| s.process = process);
    assert_eq!(host.processes(&pane).unwrap().pids, [30, 20]);
    let image = |pid| host.image_of(pid).map(|i| i.image);
    assert_eq!(image(20).as_deref(), Some("C:/tools/claude.exe"));
    assert_eq!(image(10).as_deref(), Some("C:/Windows/System32/cmd.exe"));
    assert_eq!(image(99), None);
    // With a system reader, only the system is asked.
    let reader: ImageReader = Box::new(|pid| (pid == 7).then(|| "C:/x/agy.exe".to_owned()));
    let host = RexHost::with_api(fake.clone(), spec(&w, "t1"), Some(reader), quick()).unwrap();
    host.processes(&pane).unwrap();
    assert_eq!(
        host.image_of(7).map(|i| i.image).as_deref(),
        Some("C:/x/agy.exe")
    );
    assert_eq!(host.image_of(20), None);
}

#[test]
fn an_agent_and_its_status_are_read_from_the_terminal() {
    let shell = json!({"pid": 10, "name": "cmd.exe"});
    let at_prompt = json!({"child": shell, "foreground": shell});
    let claude = json!({"child": shell,
        "foreground": {"pid": 20, "name": "claude.exe", "path": "C:/tools/claude.exe"}});
    let node = json!({"child": shell, "foreground": {"pid": 30, "name": "node.exe"},
        "ancestors": [{"pid": 20, "name": "cmd.exe"}]});
    let under_node = json!({"child": shell, "foreground": {"pid": 30, "name": "git.exe"},
        "ancestors": [{"pid": 20, "path": "/usr/local/bin/codex"}]});
    let none = json!({"records": []});
    let says = |state: &str, app: &str| {
        json!({"records": [
        {"id": "sub", "state": "working", "app": "other"},
        {"state": state, "app": app}]})
    };
    let seen = |p: &Value, s: &Value, made: Option<&str>| {
        let (agent, state) = observe(p, s, made);
        (agent, state)
    };
    let some = |kind: &str, state: &str| (Some(kind.to_owned()), state.to_owned());
    let nobody = (None, "idle".to_owned());
    // Only a shell: nobody, whatever was reported or meant.
    assert_eq!(seen(&at_prompt, &none, Some("claude")), nobody);
    assert_eq!(seen(&at_prompt, &says("working", "claude"), None), nobody);
    assert_eq!(seen(&json!({}), &none, Some("claude")), nobody);
    // The program's name says who; one that has reported nothing is idle.
    assert_eq!(seen(&claude, &none, None), some("claude", "idle"));
    assert_eq!(seen(&under_node, &none, None), some("codex", "idle"));
    for (reported, want) in [
        ("working", "working"),
        ("blocked", "blocked"),
        ("done", "done"),
        ("idle", "idle"),
        ("error", "idle"),
        ("later", "idle"),
    ] {
        let got = seen(&claude, &says(reported, "claude"), None);
        assert_eq!(got, some("claude", want), "{reported}");
    }
    // A CLI run through another program: the pane's own agent, else the one the report names.
    assert_eq!(seen(&node, &none, Some("codex")), some("codex", "idle"));
    assert_eq!(
        seen(&node, &says("working", "agy"), None),
        some("agy", "working")
    );
    assert_eq!(seen(&node, &says("working", "vim"), None), nobody);
    assert_eq!(seen(&node, &none, None), nobody);
    // The record without an id is the terminal's own; with none, the first.
    let only_sub = json!({"records": [{"id": "a", "state": "blocked", "app": "claude"}]});
    assert_eq!(seen(&claude, &only_sub, None), some("claude", "blocked"));
}

fn agent_of<'a>(all: &'a [AgentInfo], pane: &HostPane) -> &'a AgentInfo {
    all.iter().find(|a| a.pane_id == pane.pane_id).unwrap()
}

#[test]
fn agents_count_each_panes_changes_and_stamp_finished_work() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let a = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    let b = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    fake.add("work");
    let shell = json!({"pid": 10, "name": "cmd.exe"});
    let running = json!({"child": shell, "foreground": {"pid": 20, "name": "claude.exe"}});
    let set = |pane: &HostPane, state: &str| {
        fake.with(pane, |s| {
            s.process = running.clone();
            s.status = json!({"records": [{"state": state, "app": "claude"}]});
        });
    };
    let all = host.agents().unwrap();
    assert_eq!(all.len(), 2, "only this home's panes");
    let first = agent_of(&all, &a);
    assert_eq!(
        (first.agent.clone(), first.agent_status.as_str()),
        (None, "idle")
    );
    assert_eq!((first.state_change_seq, first.completion_seq), (1, None));
    assert_eq!(first.terminal_id, a.terminal_id);
    assert_eq!(first.cwd.as_deref(), w.lane.to_str());
    assert!(!first.launch_pending);
    assert_eq!(first.agent_session, None);
    // The line is typed: launching until the agent shows.
    host.run_agent(&a, &w.agent, AgentArgs::none()).unwrap();
    let all = host.agents().unwrap();
    assert!(agent_of(&all, &a).launch_pending);
    assert!(!agent_of(&all, &b).launch_pending);
    assert_eq!(agent_of(&all, &a).state_change_seq, 1, "nothing changed");
    set(&a, "working");
    let all = host.agents().unwrap();
    let now = agent_of(&all, &a);
    assert_eq!(now.agent.as_deref(), Some("claude"));
    assert_eq!(
        (now.agent_status.as_str(), now.launch_pending),
        ("working", false)
    );
    assert_eq!((now.state_change_seq, now.completion_seq), (2, None));
    assert_eq!(agent_of(&all, &b).state_change_seq, 1);
    // Work that ends is stamped; the stamps count across the panes.
    set(&a, "idle");
    set(&b, "blocked");
    host.agents().unwrap();
    set(&b, "done");
    let all = host.agents().unwrap();
    assert_eq!(agent_of(&all, &a).completion_seq, Some(1));
    assert_eq!(agent_of(&all, &a).state_change_seq, 3);
    assert_eq!(agent_of(&all, &b).completion_seq, Some(2));
    // Idle to idle again stamps nothing; a second piece of work stamps anew.
    set(&a, "working");
    host.agents().unwrap();
    set(&a, "done");
    let all = host.agents().unwrap();
    assert_eq!(agent_of(&all, &a).completion_seq, Some(3));
    assert_eq!(agent_of(&all, &a).state_change_seq, 5);
    assert_eq!(agent_of(&all, &b).completion_seq, Some(2));
    // A wait that followed no work finishes none: an agent's question as it starts.
    set(&a, "idle");
    host.agents().unwrap();
    set(&a, "blocked");
    host.agents().unwrap();
    set(&a, "idle");
    let all = host.agents().unwrap();
    assert_eq!(agent_of(&all, &a).completion_seq, Some(3));
    // A wait in the middle of work does not end it; the rest after it does.
    set(&a, "working");
    host.agents().unwrap();
    set(&a, "blocked");
    let all = host.agents().unwrap();
    assert_eq!(agent_of(&all, &a).completion_seq, Some(3));
    set(&a, "idle");
    let all = host.agents().unwrap();
    assert_eq!(agent_of(&all, &a).completion_seq, Some(4));
    // A turn too short to be seen at work still ends in "done".
    set(&a, "done");
    let all = host.agents().unwrap();
    assert_eq!(agent_of(&all, &a).completion_seq, Some(5));
}

/// What the agent in a terminal reports to rex is what its lane shows: the report is read
/// into the host's agent list, and the lane views are derived from that list as from
/// rex's. The derivation also reads the worktree's hook row, which can only hold an idle
/// lane busy or waiting, and the lane's own memory, which settles a finished turn.
#[test]
fn a_lane_shows_what_its_agent_reports_to_rex() {
    use crate::flows::lane_views::LaneViews;
    use keitora_core::health::HookEvidence;
    use keitora_core::session::SessionKey;
    use keitora_core::status::derive::SETTLE;
    use keitora_core::status::model::{Presence, ProjectEvidence, View};

    const T0_MS: i64 = 1_700_000_000_000;
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let agent = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    let plain = host.create(&w.lane, &pane_vars(), None).unwrap();
    let key = |wt: &str| SessionKey {
        project: "proj".into(),
        worktree: wt.into(),
    };
    let lanes = [
        (key("alpha"), agent.pane_id.clone()),
        (key("bravo"), plain.pane_id.clone()),
    ];
    let shell = json!({"pid": 10, "name": "cmd.exe"});
    let running = json!({"child": shell, "foreground": {"pid": 20, "name": "claude.exe"}});
    fake.with(&agent, |s| s.process = running.clone());
    let report = |records: Value| fake.with(&agent, |s| s.status = json!({ "records": records }));
    let says = |state: &str| json!([{"state": state, "app": "claude"}]);

    let views = LaneViews::new();
    let base = Instant::now();
    let rows = |hook: Option<HookEvidence>| {
        let evidence = ProjectEvidence {
            db_path: "D:/repos/proj/tasks.db".into(),
            configured: Vec::new(),
            rows: hook.map(|h| ("alpha".to_owned(), h)).into_iter().collect(),
        };
        HashMap::from([("proj".to_owned(), evidence)])
    };
    // One poll pass at `at` after the start: the host's list, then the views of both lanes.
    let pass = |at: Duration, hook: Option<HookEvidence>| -> (View, View) {
        let list = host.agents().unwrap();
        let now_ms = T0_MS + at.as_millis() as i64;
        views.derive_from(&lanes, &list, &rows(hook), base + at, now_ms);
        let (all, _) = views.views();
        (all[0].1.clone(), all[1].1.clone())
    };
    let secs = Duration::from_secs;

    // The agent runs and has reported nothing: idle. A plain shell has no agent.
    let (alpha, bravo) = pass(secs(0), None);
    assert_eq!((alpha.agent, alpha.state), (Presence::Present, "idle"));
    assert_eq!(alpha.agent_kind.as_deref(), Some("claude"));
    assert_eq!(alpha.herdr_status.as_deref(), Some("idle"));
    assert_eq!(alpha.completion_seq, None);
    assert_eq!((bravo.agent, bravo.state), (Presence::Absent, "offline"));

    report(says("working"));
    let (alpha, _) = pass(secs(10), None);
    assert_eq!((alpha.state, alpha.settled), ("busy", false));

    // Blocked (a permission prompt) is a lane waiting on the user.
    report(says("blocked"));
    let (alpha, _) = pass(secs(20), None);
    assert_eq!(alpha.state, "waiting");
    assert_eq!(alpha.herdr_status.as_deref(), Some("blocked"));

    // A finished turn: stamped at once, and idle once it has held for the settle time.
    report(says("working"));
    assert_eq!(pass(secs(30), None).0.state, "busy");
    report(says("done"));
    let (alpha, _) = pass(secs(40), None);
    assert_eq!((alpha.state, alpha.settled), ("busy", false));
    assert_eq!(alpha.completion_seq, Some(1));
    let (alpha, _) = pass(secs(40) + SETTLE, None);
    assert_eq!((alpha.state, alpha.settled), ("idle", true));
    assert_eq!(alpha.herdr_status.as_deref(), Some("done"));
    assert_eq!(alpha.completion_seq, Some(1));

    // The same after work that ends with no report left (the record cleared: idle).
    report(says("working"));
    assert_eq!(pass(secs(50), None).0.state, "busy");
    report(json!([]));
    pass(secs(60), None);
    let (alpha, _) = pass(secs(60) + SETTLE, None);
    assert_eq!((alpha.state, alpha.settled), ("idle", true));
    assert_eq!(alpha.completion_seq, Some(2));

    // The hook row is evidence only: a newer busy row holds the idle lane busy, and no row
    // makes the plain shell's lane live.
    let hook = HookEvidence {
        state: "busy".into(),
        written_ms: Some(T0_MS + 70_000),
        session_id: None,
    };
    let (alpha, bravo) = pass(secs(71), Some(hook));
    assert_eq!((alpha.state, alpha.settled), ("busy", false));
    assert_eq!(bravo.state, "offline");
}

/// An Enter waits out the gap after typed text, and only then: an agent takes an Enter that
/// arrives with the text for part of a paste.
#[test]
fn an_enter_keeps_its_distance_from_the_text_before_it() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let gap = Duration::from_millis(150);
    let tuning = RexTuning {
        enter_gap: gap,
        ..quick()
    };
    let host = RexHost::with_api(fake.clone(), spec(&w, "t1"), None, tuning).unwrap();
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    // No text before it: at once.
    let start = Instant::now();
    host.send_keys(&pane, PaneKey::Enter).unwrap();
    assert!(start.elapsed() < gap);
    // After text: the gap, counted from the text.
    host.send_text(&pane, "hello").unwrap();
    let typed = Instant::now();
    host.send_keys(&pane, PaneKey::Enter).unwrap();
    assert!(typed.elapsed() >= gap);
    // The gap is spent: a second Enter, and any other key after text, go at once.
    let start = Instant::now();
    host.send_keys(&pane, PaneKey::Enter).unwrap();
    host.send_text(&pane, "hello").unwrap();
    host.send_keys(&pane, PaneKey::Escape).unwrap();
    host.send_keys(&pane, PaneKey::Enter).unwrap();
    assert!(start.elapsed() < gap);
    // Text typed long ago needs no wait.
    host.send_text(&pane, "hello").unwrap();
    std::thread::sleep(gap);
    let start = Instant::now();
    host.send_keys(&pane, PaneKey::Enter).unwrap();
    assert!(start.elapsed() < gap);
}

/// The gap is one between two writes at the server: it starts when the text's write is
/// answered, however long that took.
#[test]
fn an_enters_distance_is_counted_from_the_texts_answer() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let gap = Duration::from_millis(150);
    let tuning = RexTuning {
        enter_gap: gap,
        ..quick()
    };
    let host = RexHost::with_api(fake.clone(), spec(&w, "t1"), None, tuning).unwrap();
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    lock(&fake.st).write_wait = Duration::from_millis(120);
    host.send_text(&pane, "hello").unwrap();
    let answered = Instant::now();
    lock(&fake.st).write_wait = Duration::ZERO;
    host.send_keys(&pane, PaneKey::Enter).unwrap();
    assert!(answered.elapsed() >= gap, "{:?}", answered.elapsed());
    assert_eq!(fake.with(&pane, |s| s.written.clone()), ["hello", "\r"]);
}

/// A create whose answer was lost is sent again with the same key, so the session the server
/// made the first time is the one the pane gets and no second one is made.
#[test]
fn a_create_whose_answer_was_lost_makes_one_session() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    lock(&fake.st).lose_create = true;
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    assert_eq!(fake.labels(), ["keitora/t1/alpha"]);
    let creates = fake
        .calls()
        .iter()
        .filter(|c| *c == "session.create")
        .count();
    assert_eq!(creates, 2);
    host.send_text(&pane, "hello").unwrap();
    assert_eq!(fake.with(&pane, |s| s.written.clone()), ["hello"]);
    // Each create has a key of its own: a second pane is a second session.
    let keys = lock(&fake.st).keyed.len();
    host.create(&w.lane, &pane_vars(), None).unwrap();
    assert_eq!(lock(&fake.st).keyed.len(), keys + 1);
    assert_eq!(fake.labels().len(), 2);
}

/// A connection the server continued is still attached to its sessions: nothing is attached
/// again, and what was missed meanwhile is read again.
#[test]
fn a_continued_connection_keeps_its_attachments_and_reads_again() {
    let (fake, w) = (Fake::hearing(), world());
    let host = host(&fake, &w);
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    host.send_text(&pane, "one").unwrap();
    assert!(fake.take_calls().iter().any(|c| c == "session.attach"));
    let before = lock(&host.state).changed_all;
    fake.send(ClientEvent::Resumed);
    wait_until("the continued connection is heard", WAIT, TICK, || {
        lock(&host.state).changed_all > before
    });
    host.send_text(&pane, "two").unwrap();
    let calls = fake.take_calls();
    assert!(!calls.iter().any(|c| c == "session.attach"), "{calls:?}");
    assert_eq!(fake.with(&pane, |s| s.written.clone()), ["one", "two"]);
}

#[test]
fn a_launch_that_shows_no_agent_stops_counting_as_one() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let tuning = RexTuning {
        launch_grace: Duration::ZERO,
        ..quick()
    };
    let host = RexHost::with_api(fake.clone(), spec(&w, "t1"), None, tuning).unwrap();
    let pane = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    host.run_agent(&pane, &w.agent, AgentArgs::none()).unwrap();
    assert!(!host.agents().unwrap()[0].launch_pending);
}

#[test]
fn a_pane_whose_shell_ended_leaves_the_lists_and_its_session_is_ended() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let kept = host.create(&w.lane, &pane_vars(), None).unwrap();
    let ended = host.create(&w.lane, &pane_vars(), None).unwrap();
    assert_eq!(host.agents().unwrap().len(), 2);
    fake.with(&ended, |s| s.block = None);
    // The terminal no longer answers: the pane is left out, and the next look asks the session.
    assert_eq!(host.agents().unwrap().len(), 1);
    assert_eq!(host.agents().unwrap().len(), 1);
    assert_eq!(fake.labels().len(), 2);
    assert_eq!(host.list().unwrap(), std::slice::from_ref(&kept));
    assert_eq!(fake.labels().len(), 1, "the empty session is ended");
    // Closing what is already gone is a close.
    assert_eq!(host.close(&ended), Ok(()));
    assert_eq!(host.list().unwrap(), [kept]);
}

#[test]
fn close_ends_only_a_session_of_this_home() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    let theirs = fake.add("work");
    let other_home = fake.add("keitora/t2/alpha");
    for p in [&theirs, &other_home] {
        assert!(matches!(host.close(p), Err(HostError::Refused(_))));
    }
    let junk = HostPane {
        pane_id: "w1:p1".into(),
        terminal_id: "t1".into(),
    };
    assert!(matches!(host.close(&junk), Err(HostError::Refused(_))));
    host.close(&pane).unwrap();
    assert_eq!(fake.labels(), ["work", "keitora/t2/alpha"]);
}

#[test]
fn adopt_keeps_the_saved_panes_still_there_and_stop_ends_only_ours() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let first = host(&fake, &w);
    let a = first.create(&w.lane, &pane_vars(), None).unwrap();
    let b = first.create(&w.lane, &pane_vars(), None).unwrap();
    first.close(&b).unwrap();
    fake.add("work");
    fake.add("keitora/t2/alpha");
    // Another run of the app, on the same home.
    let second = host(&fake, &w);
    assert_eq!(second.start().unwrap().how, HostStart::Adopted);
    let stranger = fake.add("elsewhere");
    let saved = [a.clone(), b, stranger];
    assert_eq!(second.adopt(&saved).unwrap(), std::slice::from_ref(&a));
    second.send_text(&a, "hello").unwrap();
    assert_eq!(second.stop(), Ok(()));
    assert_eq!(fake.labels(), ["work", "keitora/t2/alpha", "elsewhere"]);
    assert_eq!(second.start().unwrap().how, HostStart::Started);
}

#[test]
fn a_lost_connection_that_comes_back_says_nothing() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    host.start().unwrap();
    let gone = host.exited().unwrap();
    let before = lock(&fake.st).connects;
    fake.closed.store(true, Ordering::SeqCst);
    wait_until("a reconnect", WAIT, TICK, || {
        lock(&fake.st).connects > before
    });
    assert!(gone.recv_timeout(Duration::from_millis(50)).is_err());
    assert_eq!(host.gone(), None);
}

#[test]
fn a_connection_lost_for_good_tells_the_listeners_once() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    host.start().unwrap();
    let gone = host.exited().unwrap();
    lock(&fake.st).down = true;
    fake.closed.store(true, Ordering::SeqCst);
    let why = gone.recv_timeout(WAIT).unwrap();
    assert!(why.contains("rex"), "{why}");
    assert_eq!(host.gone(), Some(why.clone()));
    // A listener that asks afterwards hears it too, and a new start clears it.
    assert_eq!(host.exited().unwrap().recv_timeout(WAIT), Ok(why));
    lock(&fake.st).down = false;
    host.start().unwrap();
    assert_eq!(host.gone(), None);
}

#[test]
fn a_stop_is_not_reported_as_the_server_going_away() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = host(&fake, &w);
    host.start().unwrap();
    let gone = host.exited().unwrap();
    host.stop().unwrap();
    lock(&fake.st).down = true;
    fake.closed.store(true, Ordering::SeqCst);
    assert!(gone.recv_timeout(Duration::from_millis(100)).is_err());
    assert_eq!(host.gone(), None);
}

/// A port that records which pane each open named, and opens nothing.
#[derive(Default)]
struct Opened(Mutex<Vec<String>>);

impl StreamPort for Opened {
    fn open(&self, pane: &PaneId, _: Size, _: u16) -> Result<Box<dyn Link>, LinkError> {
        lock(&self.0).push(pane.0.clone());
        Err(LinkError::Closed)
    }
}

#[test]
fn the_pane_port_opens_only_this_homes_terminals_by_their_whole_name() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    let host = Arc::new(host(&fake, &w));
    assert!(
        host.stream_port().is_none(),
        "a scripted host has no server"
    );
    let opened = Arc::new(Opened::default());
    let port = host.port_over(opened.clone());
    let size = Size { cols: 80, rows: 24 };
    let open = |terminal: &str| port.open(&PaneId(terminal.to_owned()), size, 0).err();
    let pane = host.create(&w.lane, &pane_vars(), None).unwrap();
    // A pane another run of the app made is found by asking the server.
    let adopted = fake.add("keitora/t1/bravo");
    let theirs = fake.add("work");
    assert_eq!(open(&pane.terminal_id), Some(LinkError::Closed));
    assert_eq!(open(&adopted.terminal_id), Some(LinkError::Closed));
    assert_eq!(open(&theirs.terminal_id), Some(LinkError::NotFound));
    assert_eq!(open("t9"), Some(LinkError::NotFound));
    assert_eq!(*lock(&opened.0), [pane.pane_id, adopted.pane_id]);
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_test_homes_spec_carries_its_own_tag_lanes_and_environment() {
    use keitora_core::run::PaneEnv;
    use keitora_test_home::TestHome;
    let sb = TestHome::temp(&keitora_surfaces::World::standard());
    let mut settings = sb.run_settings().unwrap();
    let lanes = crate::Home::new(&settings).unwrap().server_lanes().unwrap();
    let spec = rex_home_spec(&lanes, &settings, None).unwrap();
    let homes = settings.homes.clone().unwrap();
    assert_eq!(spec.tag, home_tag(&homes.data_dir));
    assert_eq!(spec.earlier_tags, [path_tag(&homes.data_dir)]);
    assert_eq!(
        spec.server_mark,
        Some(homes.data_dir.join(SERVER_MARK_FILE))
    );
    assert!(!spec.allowed.is_empty());
    assert_eq!(spec.allowed.len(), lanes.lanes.len());
    assert_eq!(spec.pane_vars.len(), lanes.pane_vars.len());
    assert_eq!(spec.update_home.as_deref(), Some(homes.user.home.as_path()));
    assert!(spec.forbidden.is_empty());
    // A Test home's panes take the run's environment, which names the Test home; a stock
    // home's take the rex server's and only the pane's own variables on top.
    assert_eq!(homes.pane_env, PaneEnv::Process);
    assert_eq!(spec.base_env.len(), settings.spawn_env.pairs().len());
    settings.homes.as_mut().unwrap().pane_env = PaneEnv::Stock;
    let stock = rex_home_spec(&lanes, &settings, Some(Path::new("/app/keitora-app"))).unwrap();
    assert_eq!(stock.base_env, []);
    assert_eq!(stock.forbidden, [PathBuf::from("/app")]);
    // A run without a home has no terminal server, and a network address is no local one.
    let demo = keitora_core::run::RunSettings::demo();
    assert!(rex_home_spec(&lanes, &demo, None).is_err());
    // A Test home given no address never asks the machine's rex for one.
    assert!(!homes.rex_lookup && homes.rex_endpoint.is_none());
    let why = rex_home_host(&lanes, &settings, None).err().unwrap();
    assert!(why.contains("KEITORA_REX_ENDPOINT"), "{why}");
    settings.homes.as_mut().unwrap().rex_endpoint = Some("tcp://203.0.113.1:7000".into());
    let why = rex_home_host(&lanes, &settings, None).err().unwrap();
    assert!(why.contains("KEITORA_REX_ENDPOINT"), "{why}");
    settings.homes.as_mut().unwrap().rex_endpoint = Some("npipe:////./pipe/rex-x".into());
    let host = rex_home_host(&lanes, &settings, None).unwrap();
    assert_eq!(host.label_prefix(), format!("keitora/{}/", spec.tag));
}

/// A hearing host with two panes made for the agent, read once, and its change messages.
fn heard_pair(fake: &Arc<Fake>, w: &World, tuning: RexTuning) -> (RexHost, [HostPane; 2]) {
    let host = RexHost::with_api(fake.clone(), spec(w, "t1"), None, tuning).unwrap();
    let a = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    let b = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    assert_eq!(host.agents().unwrap().len(), 2);
    fake.take_calls();
    (host, [a, b])
}

/// The agent in `pane` reports `state`, as the server would next answer.
fn reports(fake: &Fake, pane: &HostPane, state: &str) {
    fake.with(pane, |s| {
        s.process = json!({"child": {"pid": 10, "name": "cmd.exe"},
            "foreground": {"pid": 20, "name": "claude.exe"}});
        s.status = json!({"records": [{"state": state, "app": "claude"}]});
    });
}

fn status_of(host: &RexHost, pane: &HostPane) -> String {
    agent_of(&host.agents().unwrap(), pane).agent_status.clone()
}

const READ_BOTH: [&str; 2] = [
    "com.superlogical.terminal.process",
    "com.superlogical.terminal.program_status",
];

#[test]
fn a_host_that_hears_nothing_has_no_changes_to_tell() {
    let (fake, w) = (Arc::new(Fake::default()), world());
    assert!(host(&fake, &w).changes().is_none());
}

#[test]
fn a_quiet_look_asks_the_terminals_nothing() {
    let (fake, w) = (Fake::hearing(), world());
    let (host, [a, _]) = heard_pair(&fake, &w, quick());
    let first = host.agents().unwrap();
    for _ in 0..3 {
        assert_eq!(host.agents().unwrap(), first);
    }
    assert_eq!(lock(&fake.st).calls, [] as [&str; 0], "not even the list");
    // What no event told of is not seen before the refresh.
    reports(&fake, &a, "working");
    assert_eq!(status_of(&host, &a), "idle");
    // The pane list asks for the sessions, and no terminal.
    assert_eq!(host.list().unwrap().len(), 2);
    assert_eq!(lock(&fake.st).calls, ["session.list"]);
}

#[test]
fn a_terminals_event_reads_that_pane_again_and_tells_the_reader() {
    let (fake, w) = (Fake::hearing(), world());
    let (host, [a, b]) = heard_pair(&fake, &w, quick());
    let woke = host.changes().unwrap();
    reports(&fake, &a, "working");
    reports(&fake, &b, "working");
    for name in ["program_status_changed", "process_changed", "child_exited"] {
        fake.terminal_event(&a, name);
        assert_eq!(woke.recv_timeout(WAIT), Ok(()), "{name}");
    }
    let all = host.agents().unwrap();
    let now = agent_of(&all, &a);
    assert_eq!(now.agent.as_deref(), Some("claude"));
    assert_eq!(now.agent_status, "working");
    assert_eq!(now.state_change_seq, 2);
    assert_eq!(agent_of(&all, &b).agent_status, "idle", "no event, no look");
    // The shell's exit also has the session asked for its terminal again.
    let calls = fake.take_calls();
    assert_eq!(calls[0], "session.list_blocks");
    assert_eq!(calls[1..], READ_BOTH);
    // The work ends: the rule that stamps finished work runs on what the events brought.
    reports(&fake, &a, "idle");
    fake.terminal_event(&a, "program_status_changed");
    woke.recv_timeout(WAIT).unwrap();
    let all = host.agents().unwrap();
    assert_eq!(agent_of(&all, &a).completion_seq, Some(1));
    assert_eq!(agent_of(&all, &a).state_change_seq, 3);
    assert_eq!(fake.take_calls(), READ_BOTH);
    // A title, a bell, a copy, and another home's or another client's session tell nothing.
    for name in ["title_changed", "bell", "clipboard_written", "later"] {
        fake.terminal_event(&a, name);
    }
    fake.terminal_event(&fake.add("work"), "program_status_changed");
    fake.terminal_event(&fake.add("keitora/t2/alpha"), "process_changed");
    assert!(woke.recv_timeout(Duration::from_millis(50)).is_err());
    host.agents().unwrap();
    assert_eq!(fake.take_calls(), [] as [&str; 0]);
}

#[test]
fn a_new_connection_attaches_again_and_reads_every_pane() {
    let (fake, w) = (Fake::hearing(), world());
    let (host, [a, b]) = heard_pair(&fake, &w, quick());
    let woke = host.changes().unwrap();
    // Reported while no connection was there to hear it.
    reports(&fake, &a, "working");
    reports(&fake, &b, "blocked");
    fake.reconnect();
    woke.recv_timeout(WAIT).unwrap();
    assert_eq!(status_of(&host, &a), "working");
    assert_eq!(status_of(&host, &b), "blocked");
    let calls = fake.take_calls();
    let count = |m: &str| calls.iter().filter(|c| *c == m).count();
    assert_eq!(count("session.attach"), 2, "{calls:?}");
    assert_eq!(count(READ_BOTH[0]), 2, "{calls:?}");
    assert_eq!(count(READ_BOTH[1]), 2, "{calls:?}");
    // Attached again, its events are heard again, and a quiet look asks nothing.
    host.agents().unwrap();
    assert_eq!(fake.take_calls(), [] as [&str; 0]);
}

#[test]
fn dropped_events_have_every_pane_read_again() {
    let (fake, w) = (Fake::hearing(), world());
    let (host, [a, b]) = heard_pair(&fake, &w, quick());
    let woke = host.changes().unwrap();
    reports(&fake, &a, "working");
    reports(&fake, &b, "working");
    fake.send(ClientEvent::Missed);
    woke.recv_timeout(WAIT).unwrap();
    assert_eq!(status_of(&host, &a), "working");
    assert_eq!(status_of(&host, &b), "working");
}

#[test]
fn a_change_no_event_told_of_is_seen_at_the_refresh() {
    let (fake, w) = (Fake::hearing(), world());
    let tuning = RexTuning {
        refresh: Duration::from_millis(150),
        ..quick()
    };
    let (host, [a, _]) = heard_pair(&fake, &w, tuning);
    reports(&fake, &a, "working");
    let before = Instant::now();
    let unseen = status_of(&host, &a) == "idle";
    assert!(unseen || before.elapsed() >= Duration::from_millis(150));
    wait_until("the refresh", WAIT, TICK, || {
        status_of(&host, &a) == "working"
    });
}

#[test]
fn a_closed_terminal_and_an_ended_session_take_their_panes_away() {
    let (fake, w) = (Fake::hearing(), world());
    let (host, [a, b]) = heard_pair(&fake, &w, quick());
    let kept = host.create(&w.lane, &pane_vars(), None).unwrap();
    assert_eq!(host.agents().unwrap().len(), 3);
    let woke = host.changes().unwrap();
    // The terminal closes: the session is asked again, and has none.
    fake.with(&a, |s| s.block = None);
    fake.event(
        "session_event",
        &a,
        json!({"event": {"type": "block_closed", "payload": {"block_id": a.terminal_id}}}),
    );
    woke.recv_timeout(WAIT).unwrap();
    let left = host.agents().unwrap();
    assert_eq!(left.len(), 2);
    assert!(left.iter().all(|x| x.pane_id != a.pane_id));
    // The session ends (another client's doing): gone before anything is asked.
    let rex = RexPane::parse(&b.pane_id).unwrap();
    lock(&fake.st).sessions.retain(|s| s.id != rex.session());
    fake.take_calls();
    fake.event("session_destroyed", &b, json!({}));
    woke.recv_timeout(WAIT).unwrap();
    assert!(!lock(&host.state).panes.contains_key(&b.pane_id));
    assert_eq!(lock(&fake.st).calls, [] as [&str; 0]);
    let left = host.agents().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].pane_id, kept.pane_id);
    assert_eq!(host.list().unwrap(), [kept]);
}

/// A list of sessions asked for before a pane was made, and answered after, lacks the pane:
/// the pane is kept, with the agent it was made for.
#[test]
fn a_list_older_than_a_new_pane_forgets_nothing() {
    let (fake, w) = (Fake::hearing(), world());
    let host = Arc::new(host(&fake, &w));
    host.create(&w.lane, &pane_vars(), None).unwrap();
    let made: Arc<Mutex<Option<HostPane>>> = Arc::default();
    let (h, m, lane, agent) = (host.clone(), made.clone(), w.lane.clone(), w.agent.clone());
    *lock(&fake.after_list) = Some(Box::new(move || {
        *lock(&m) = h.create(&lane, &pane_vars(), Some(&agent)).ok();
    }));
    assert_eq!(
        host.list().unwrap().len(),
        1,
        "the list as it was asked for"
    );
    let new = lock(&made).take().expect("the pane was made");
    host.run_agent(&new, &w.agent, AgentArgs::none())
        .expect("still the pane made for the agent");
    assert_eq!(host.agents().unwrap().len(), 2);
    assert_eq!(host.list().unwrap().len(), 2);
}

#[test]
fn a_pane_made_since_the_last_look_is_read_without_an_event() {
    let (fake, w) = (Fake::hearing(), world());
    let (host, _) = heard_pair(&fake, &w, quick());
    let new = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    reports(&fake, &new, "working");
    assert_eq!(status_of(&host, &new), "working");
    let calls = fake.take_calls();
    assert_eq!(calls[calls.len() - 2..], READ_BOTH, "{calls:?}");
}

/// The fake's server is the run named `id`.
fn runs_as(fake: &Fake, id: &str) {
    lock(&fake.st).instance = Some(id.to_owned());
}

// A rex server that starts again brings its sessions back under their ids, each a new shell
// with nothing running in it. A home that connected to the earlier run ends them and reads the
// server as newly started, so its lanes resume and none passes for a pane with an agent.
#[test]
fn sessions_a_restarted_server_restored_are_ended_and_the_start_reads_as_new() {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join(SERVER_MARK_FILE);
    let (fake, w) = (Arc::new(Fake::default()), world());
    runs_as(&fake, "run-1");
    let ours = fake.add("keitora/t1/alpha");
    fake.add("keitora/other/alpha");
    fake.add("work");
    let spec = || {
        let mut spec = spec(&w, "t1");
        spec.server_mark = Some(mark.clone());
        spec
    };

    // The first connect notes the run and takes the sessions as they are.
    let host = host_of(&fake, spec());
    assert_eq!(host.start().unwrap().how, HostStart::Adopted);
    assert_eq!(std::fs::read_to_string(&mark).unwrap(), "run-1");
    // The same run again, in this process or a later one: still the panes it made.
    assert_eq!(host.start().unwrap().how, HostStart::Adopted);
    let again = host_of(&fake, spec());
    assert_eq!(again.start().unwrap().how, HostStart::Adopted);
    assert_eq!(
        again.adopt(std::slice::from_ref(&ours)).unwrap(),
        std::slice::from_ref(&ours)
    );

    // Another run with the same sessions: ours are ended, the others left.
    runs_as(&fake, "run-2");
    let later = host_of(&fake, spec());
    assert_eq!(later.start().unwrap().how, HostStart::Started);
    assert_eq!(fake.labels(), ["keitora/other/alpha", "work"]);
    assert_eq!(later.adopt(std::slice::from_ref(&ours)).unwrap(), []);
    assert_eq!(std::fs::read_to_string(&mark).unwrap(), "run-2");
    // What the home makes on this run is adopted on the next start.
    fake.add("keitora/t1/alpha");
    assert_eq!(later.start().unwrap().how, HostStart::Adopted);
}

// With nowhere to note the run, or a server that names none, the sessions found are kept.
#[test]
fn a_host_that_cannot_tell_the_servers_run_keeps_the_sessions_it_finds() {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join(SERVER_MARK_FILE);
    let (fake, w) = (Arc::new(Fake::default()), world());
    fake.add("keitora/t1/alpha");

    // A server that names no run: nothing is noted.
    let marked = || {
        let mut spec = spec(&w, "t1");
        spec.server_mark = Some(mark.clone());
        spec
    };
    assert_eq!(
        host_of(&fake, marked()).start().unwrap().how,
        HostStart::Adopted
    );
    assert!(!mark.exists());

    // No note kept: a changed run is not seen.
    runs_as(&fake, "run-1");
    let plain = host_of(&fake, spec(&w, "t1"));
    assert_eq!(plain.start().unwrap().how, HostStart::Adopted);
    runs_as(&fake, "run-2");
    assert_eq!(plain.start().unwrap().how, HostStart::Adopted);
    assert!(!mark.exists());

    // An empty note counts as none.
    std::fs::write(&mark, "  \n").unwrap();
    assert_eq!(
        host_of(&fake, marked()).start().unwrap().how,
        HostStart::Adopted
    );
    assert_eq!(std::fs::read_to_string(&mark).unwrap(), "run-2");
    assert_eq!(fake.labels(), ["keitora/t1/alpha"]);
}
