use super::*;
use std::{
    path::Path,
    process::{Child, ChildStdin},
    sync::atomic::{AtomicU64, Ordering},
};

pub enum Event {
    Progress(&'static str),
    Finished(R<State>),
}
pub fn spawn(
    target: Option<String>,
) -> (
    mpsc::Receiver<Event>,
    mpsc::Sender<()>,
    thread::JoinHandle<()>,
) {
    let (events, rx) = mpsc::channel();
    let (cancel, stop) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result = run(target, stop, &events, true);
        if let Err(e) = &result {
            audit(e);
        }
        let _ = events.send(Event::Finished(result));
    });
    (rx, cancel, worker)
}
fn progress(tx: &mpsc::Sender<Event>, message: &'static str) {
    audit(message);
    let _ = tx.send(Event::Progress(message));
}
fn audit(message: &str) {
    let _ = fs::create_dir_all(dir());
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir().join("enrollment-events.jsonl"))
    {
        let _ = writeln!(file, "{}", json!({"time":now(),"stage":message}));
    }
}

struct Profile {
    path: PathBuf,
}
impl Profile {
    fn new() -> R<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = dir().join("enrollments");
        fs::create_dir_all(&root).map_err(|_| "无法创建独立登录目录")?;
        let path = root.join(format!(
            "{}-{}-{}",
            now(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).map_err(|_| "无法创建本次登录目录")?;
        let profile = Self { path };
        fs::write(
            profile.path.join("config.toml"),
            "cli_auth_credentials_store = \"file\"\n",
        )
        .map_err(|_| "无法配置独立凭证存储")?;
        Ok(profile)
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        // Resolve both paths and constrain recursive cleanup to this feature's
        // generated child directory. Never clean the active CODEX_HOME.
        if let (Ok(path), Ok(root)) = (
            self.path.canonicalize(),
            dir().join("enrollments").canonicalize(),
        ) {
            if path != root && path.starts_with(&root) {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
}
struct Server {
    child: Child,
    input: Option<ChildStdin>,
    messages: mpsc::Receiver<R<Value>>,
    reader: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn new(home: &Path) -> R<Self> {
        let mut child = Command::new(codex_path()?)
            .args(["app-server", "--stdio"])
            .env("CODEX_HOME", home)
            .current_dir(home)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "无法启动独立登录进程")?;
        let input = child.stdin.take().ok_or("独立登录输入通道不可用")?;
        let output = child.stdout.take().ok_or("独立登录输出通道不可用")?;
        let (tx, messages) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let value = line
                    .map_err(|_| "独立登录通信中断".to_owned())
                    .and_then(|l| {
                        serde_json::from_str(&l).map_err(|_| "独立登录响应异常".to_owned())
                    });
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input: Some(input),
            messages,
            reader: Some(reader),
        })
    }
    fn send(&mut self, id: Option<u8>, method: &str, params: Value) -> R<()> {
        let mut message = json!({"method":method,"params":params});
        if let Some(id) = id {
            message["id"] = json!(id);
        }
        let input = self
            .input
            .as_mut()
            .ok_or("独立登录已结束，请重新添加账号")?;
        writeln!(input, "{message}")
            .and_then(|_| input.flush())
            .map_err(|_| "无法发送独立登录请求".into())
    }
    fn rpc(
        &mut self,
        id: u8,
        method: &str,
        params: Value,
        cancel: &mpsc::Receiver<()>,
    ) -> R<Value> {
        self.send(Some(id), method, params)?;
        let start = Instant::now();
        loop {
            check_cancel(cancel)?;
            if start.elapsed() > Duration::from_secs(20) {
                return Err("独立登录请求超时".into());
            }
            if let Some(value) = self.receive()? {
                if value["id"] == id {
                    if value.get("error").is_some() {
                        return Err("Codex 拒绝独立登录请求，请检查是否有其他授权正在进行".into());
                    }
                    return Ok(value["result"].clone());
                }
            }
        }
    }
    fn receive(&self) -> R<Option<Value>> {
        match self.messages.recv_timeout(Duration::from_millis(150)) {
            Ok(Ok(v)) => Ok(Some(v)),
            Ok(Err(e)) => Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err("独立登录进程已退出".into()),
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            // A descendant can retain a pipe handle. Do not block the UI forever
            // joining a synchronous ReadFile after cancellation.
            use std::os::windows::io::AsRawHandle;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn CancelSynchronousIo(thread: *mut std::ffi::c_void) -> i32;
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while !reader.is_finished() && Instant::now() < deadline {
                unsafe {
                    CancelSynchronousIo(reader.as_raw_handle());
                }
                thread::sleep(Duration::from_millis(20));
            }
            if reader.is_finished() {
                let _ = reader.join();
            }
        }
    }
}
fn callback_port(url: &str) -> R<u16> {
    let bytes = url.as_bytes();
    let mut decoded = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(&url[i + 1..i + 3], 16) {
                decoded.push(value as char);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i] as char);
        i += 1;
    }
    let redirect = decoded
        .split("redirect_uri=")
        .nth(1)
        .ok_or("授权地址缺少本机回调信息")?;
    let prefix = ["http://localhost:", "http://127.0.0.1:"]
        .into_iter()
        .find(|prefix| redirect.starts_with(prefix))
        .ok_or("授权回调不是本机地址")?;
    redirect[prefix.len()..]
        .split('/')
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|p| *p > 0)
        .ok_or("授权回调端口异常".into())
}
fn callback_alive(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(300),
    )
    .is_ok()
}
fn check_cancel(cancel: &mpsc::Receiver<()>) -> R<()> {
    if matches!(cancel.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        Ok(())
    } else {
        Err("已取消添加账号，当前账号未切换".into())
    }
}
fn open_browser(url: &str) -> R<()> {
    if !(url.starts_with("https://auth.openai.com/")
        || url.starts_with("https://auth0.openai.com/")
        || url.starts_with("https://chatgpt.com/"))
    {
        return Err("Codex 返回的登录地址不受支持".into());
    }
    for (base, relative, flag) in [
        (
            "ProgramFiles(x86)",
            "Microsoft/Edge/Application/msedge.exe",
            "--inprivate",
        ),
        (
            "ProgramFiles",
            "Microsoft/Edge/Application/msedge.exe",
            "--inprivate",
        ),
        (
            "ProgramFiles",
            "Google/Chrome/Application/chrome.exe",
            "--incognito",
        ),
        (
            "LOCALAPPDATA",
            "Google/Chrome/Application/chrome.exe",
            "--incognito",
        ),
    ] {
        if let Some(root) = env::var_os(base) {
            let exe = PathBuf::from(root).join(relative);
            if exe.is_file() {
                if Command::new(exe)
                    .args([flag, "--new-window", url])
                    .spawn()
                    .is_ok()
                {
                    return Ok(());
                }
            }
        }
    }
    let status = Command::new(
        PathBuf::from(env::var_os("WINDIR").unwrap_or("C:/Windows".into()))
            .join("System32/rundll32.exe"),
    )
    .args(["url.dll,FileProtocolHandler", url])
    .creation_flags(0x08000000)
    .spawn();
    status.map(|_| ()).map_err(|_| "无法打开登录浏览器".into())
}
fn verify_target(state: &State, target: Option<&str>) -> R<()> {
    if target.is_some_and(|id| id != state.id) {
        Err(format!(
            "浏览器登录的是 {}，与所选账号不符，未替换原快照",
            state.label
        ))
    } else {
        Ok(())
    }
}
fn run(
    target: Option<String>,
    cancel: mpsc::Receiver<()>,
    events: &mpsc::Sender<Event>,
    browser: bool,
) -> R<State> {
    progress(events, "正在创建独立登录环境");
    let profile = Profile::new()?;
    let mut server = Server::new(&profile.path)?;
    server.rpc(1,"initialize",json!({"clientInfo":{"name":"sessiondesk-enroll","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}),&cancel)?;
    server.send(None, "initialized", json!({}))?;
    let started = server.rpc(
        2,
        "account/login/start",
        json!({"type":"chatgpt","appBrand":"codex"}),
        &cancel,
    )?;
    let login = started["loginId"]
        .as_str()
        .ok_or("登录流程未返回标识")?
        .to_owned();
    let url = started["authUrl"]
        .as_str()
        .ok_or("登录流程未返回浏览器地址")?;
    let port = callback_port(url)?;
    if !callback_alive(port) {
        return Err("登录回调未启动，请重新添加账号".into());
    }
    audit("本机授权回调已启动");
    if browser {
        open_browser(url)?;
    }
    progress(events, "等待浏览器登录，当前 Codex 保持使用中");
    let start = Instant::now();
    let mut health = Instant::now();
    let mut missing = 0;
    loop {
        if let Err(e) = check_cancel(&cancel) {
            let _ = server.send(Some(9), "account/login/cancel", json!({"loginId":login}));
            return Err(e);
        }
        if start.elapsed() > Duration::from_secs(1200) {
            return Err("添加账号等待已超过 20 分钟，请重新添加，勿刷新旧授权页".into());
        }
        if health.elapsed() > Duration::from_secs(5) {
            health = Instant::now();
            if callback_alive(port) {
                missing = 0;
            } else {
                missing += 1;
            }
            if missing >= 2 && !profile.path.join("auth.json").is_file() {
                return Err(
                    "本机登录回调已结束，请点击加号重新登录，旧浏览器页面不能继续使用".into(),
                );
            }
        }
        if let Some(message) = server.receive()? {
            if message["method"] == "account/login/completed"
                && (message["params"]["loginId"] == login || message["params"]["loginId"].is_null())
            {
                if message["params"]["success"] != true {
                    return Err("浏览器授权未完成，当前账号未切换".into());
                }
                break;
            }
        }
        // Some CLI releases persist auth.json before (or without) delivering
        // the completed notification. Accept only a valid matching identity.
        if profile.path.join("auth.json").is_file() {
            if let Ok(bytes) = fs::read(profile.path.join("auth.json")) {
                if vault::auth_email(&bytes).is_ok() {
                    audit("已收到独立登录文件");
                    break;
                }
            }
        }
    }
    progress(events, "正在核对并加密保存新账号");
    let account = server.rpc(3, "account/read", json!({"refreshToken":false}), &cancel);
    let state = match account.and_then(|v| parse_account_read(&v)) {
        Ok(state) => state,
        Err(_) => {
            let bytes = fs::read(profile.path.join("auth.json"))
                .map_err(|_| "登录完成但尚未收到凭证，请重新添加")?;
            let email = vault::auth_email(&bytes)?;
            parse_account_read(&json!({"account":{"type":"chatgpt","email":email}}))?
        }
    };
    verify_target(&state, target.as_deref())?;
    vault::save_from_home(&state.id, &profile.path)?;
    audit("账号登录状态已加密保存");
    Ok(state)
}

pub fn smoke() -> Value {
    let active = vault::home().ok().map(|p| p.join("auth.json"));
    let before = active.as_ref().and_then(|p| fs::read(p).ok());
    let (tx, rx) = mpsc::channel();
    let (cancel, stop) = mpsc::channel();
    let worker = thread::spawn(move || {
        let r = run(None, stop, &tx, false);
        let _ = tx.send(Event::Finished(r));
    });
    let mut ready = false;
    let mut cancelled = false;
    let mut error = None;
    let hold = if env::args().any(|a| a == "--enroll-wait-test") {
        30
    } else {
        0
    };
    let mut listener_alive = false;
    loop {
        match rx.recv_timeout(Duration::from_secs(35)) {
            Ok(Event::Progress(stage)) => {
                if stage.starts_with("等待浏览器") {
                    ready = true;
                    if hold > 0 {
                        thread::sleep(Duration::from_secs(hold));
                    }
                    listener_alive = callback_alive(1455);
                    let _ = cancel.send(());
                }
            }
            Ok(Event::Finished(result)) => {
                match result {
                    Err(e) => {
                        cancelled = e.starts_with("已取消");
                        error = Some(e)
                    }
                    Ok(_) => {}
                };
                break;
            }
            Err(_) => {
                let _ = cancel.send(());
                break;
            }
        }
    }
    let _ = worker.join();
    let after = active.as_ref().and_then(|p| fs::read(p).ok());
    json!({"loginFlowStarted":ready,"cancelled":cancelled,"listenerHeldSeconds":hold,"callbackListeningBeforeCancel":listener_alive,"currentAuthUnchanged":before==after,"browserOpened":false,"credentialsSubmitted":false,"error":error})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_profile_is_isolated_and_cleans_up() {
        let profile = Profile::new().unwrap();
        let path = profile.path.clone();
        assert_ne!(path, vault::home().unwrap());
        assert!(
            fs::read_to_string(path.join("config.toml"))
                .unwrap()
                .contains("\"file\"")
        );
        drop(profile);
        assert!(!path.exists());
    }
    #[test]
    fn expected_account_must_match() {
        let state =
            parse_account_read(&json!({"account":{"type":"chatgpt","email":"a@enroll.test"}}))
                .unwrap();
        assert!(verify_target(&state, None).is_ok());
        assert!(verify_target(&state, Some(&state.id)).is_ok());
        assert!(verify_target(&state, Some(&digest("b@enroll.test"))).is_err());
    }
    #[test]
    fn callback_must_be_local_and_port_valid() {
        assert_eq!(callback_port("https://auth.openai.com/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&state=test").unwrap(),1455);
        assert!(
            callback_port(
                "https://auth.openai.com/authorize?redirect_uri=https://external.test/callback"
            )
            .is_err()
        );
    }
}
