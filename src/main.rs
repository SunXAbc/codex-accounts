#![windows_subsystem = "windows"]
mod enroll;
mod notes;
mod quota;
mod speed;
mod stats;
mod transfer;
mod vault;
use eframe::egui::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
type R<T> = Result<T, String>;
const PAGE_SIZE: usize = 6;
fn dir() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(root) = exe.parent() {
            if root.join("portable.flag").is_file() {
                return root.join("data");
            }
        }
    }
    PathBuf::from(env::var_os("LOCALAPPDATA").unwrap_or_else(|| env::temp_dir().into()))
        .join("SessionDesk")
}
fn baseline() -> PathBuf {
    dir().join("baseline.sha256")
}
fn digest(key: &str) -> String {
    format!("{:x}", Sha256::digest(key.as_bytes()))
}
struct State {
    label: String,
    email: String,
    id: String,
    ids: Vec<String>,
    supported: bool,
}
fn parse(v: &Value) -> R<State> {
    let list = v["sessions"].as_array().ok_or("当前版本未返回账号列表")?;
    let id = |x: &Value| {
        x["email"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| digest(&s.trim().to_lowercase()))
    };
    let a = list
        .iter()
        .find(|x| x["isActive"] == true)
        .ok_or("无活跃 ChatGPT 登录")?;
    let key = id(a).ok_or("无法识别当前邮箱")?;
    let prefix: String = a["email"]
        .as_str()
        .unwrap_or("")
        .split('@')
        .next()
        .unwrap_or("")
        .chars()
        .take(3)
        .collect();
    Ok(State {
        label: format!("{prefix}***"),
        email: a["email"].as_str().unwrap().to_owned(),
        id: key,
        supported: v["supportsChatgptAccountSwitching"] == true,
        ids: list.iter().filter_map(id).collect(),
    })
}
fn codex_path() -> R<PathBuf> {
    if let Some(path) = env::var_os("CODEX_CLI_PATH") {
        let path = PathBuf::from(path);
        return if path.is_file() {
            Ok(path)
        } else {
            Err("CODEX_CLI_PATH 指向的程序不存在".into())
        };
    }
    let root = PathBuf::from(env::var_os("LOCALAPPDATA").unwrap_or_else(|| env::temp_dir().into()))
        .join("OpenAI/Codex/bin");
    let exe = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|f| f.path().join("codex.exe"))
        .filter(|p| p.is_file())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
        .or_else(|| {
            env::split_paths(&env::var_os("PATH").unwrap_or_default())
                .filter(|p| p.is_absolute())
                .map(|p| p.join("codex.exe"))
                .find(|p| p.is_file())
        })
        .or_else(|| {
            let output = Command::new(powershell_path())
                .args(["-NoProfile", "-NonInteractive", "-Command", "$OutputEncoding=[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false); $p=Get-AppxPackage -Name OpenAI.Codex | Sort-Object Version -Descending | Select-Object -First 1; if($p){Join-Path $p.InstallLocation 'app/resources/codex.exe'}"])
                .creation_flags(0x08000000).output().ok()?;
            if !output.status.success() { return None; }
            let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            if !path.is_file() { return None; }
            // Files in WindowsApps may be readable but not directly executable
            // from this unpackaged manager. Cache the installed CLI locally.
            let cache = dir().join("runtime").join(digest(&path.to_string_lossy())).join("codex.exe");
            let expected = path.metadata().ok()?.len();
            if cache.metadata().is_ok_and(|m|m.len()==expected) { return Some(cache); }
            vault::event("首次准备本机 Codex CLI 组件");
            fs::create_dir_all(cache.parent()?).ok()?;
            let temporary=cache.with_extension(format!("{}.tmp",std::process::id()));
            if fs::copy(&path,&temporary).ok()? != expected {let _=fs::remove_file(temporary);return None;}
            fs::rename(&temporary,&cache).ok()?;
            Some(cache)
        })
        .ok_or("未找到本机 Codex CLI")?;
    Ok(exe)
}
fn powershell_path() -> PathBuf {
    PathBuf::from(env::var_os("WINDIR").unwrap_or("C:/Windows".into()))
        .join("System32/WindowsPowerShell/v1.0/powershell.exe")
}
fn parse_account_read(value: &Value) -> R<State> {
    let account = &value["account"];
    if account["type"] != "chatgpt" {
        return Err("当前 CLI 尚未登录 ChatGPT 账号".into());
    }
    let email = account["email"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("CLI 未返回邮箱")?;
    parse(
        &json!({"supportsChatgptAccountSwitching":false,"sessions":[{"isActive":true,"email":email}]}),
    )
}
#[test]
fn basic_account_api_compatibility() {
    let state =
        parse_account_read(&json!({"account":{"type":"chatgpt","email":"a@compat.test"}})).unwrap();
    assert_eq!(state.id, digest("a@compat.test"));
    assert!(!state.supported);
    assert!(parse_account_read(&json!({"account":null})).is_err());
}
fn probe(target: Option<String>) -> R<State> {
    let mut child = Command::new(codex_path()?)
        .args(["app-server", "--stdio"])
        .creation_flags(0x08000000)
        .current_dir(env::var_os("USERPROFILE").ok_or("未找到用户目录")?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "启动失败，请检查 Codex CLI 和 PATH")?;
    let mut input = child.stdin.take().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut lines = BufReader::new(out).lines();
        let mut rpc = |i: u8, m: &str, params: Value| -> R<Value> {
            let mut msg = json!({"method":m,"params":params});
            if i > 0 {
                msg["id"] = json!(i)
            }
            writeln!(input, "{msg}").map_err(|_| "通信中断")?;
            if i == 0 {
                return Ok(Value::Null);
            }
            for l in lines.by_ref() {
                let v: Value = serde_json::from_str(&l.map_err(|_| "读取失败")?)
                    .map_err(|_| "响应格式异常")?;
                if v["id"] == i {
                    if v.get("error").is_some() {
                        return Err("Codex 拒绝请求，请刷新或重新登录".into());
                    }
                    return Ok(v["result"].clone());
                }
            }
            Err("Codex 进程已退出".into())
        };
        let result = (|| -> R<State> {
            rpc(
                1,
                "initialize",
                json!({"clientInfo":{"name":"sessiondesk","version":"1.0"},"capabilities":{"experimentalApi":true}}),
            )?;
            rpc(0, "initialized", json!({}))?;

            let list = match rpc(
                2,
                "accountSession/list",
                json!({"refreshWorkspaceMetadata":target.is_some()}),
            ) {
                Ok(list) => list,
                Err(_) if target.is_none() => {
                    return parse_account_read(&rpc(
                        5,
                        "account/read",
                        json!({"refreshToken":false}),
                    )?);
                }
                Err(e) => return Err(e),
            };
            let Some(b) = target else { return parse(&list) };
            let params = choose(&list, &b)?;
            let workspace = params["accountId"].clone();
            rpc(3, "accountSession/switch", params)?;
            let after = rpc(
                4,
                "accountSession/list",
                json!({"refreshWorkspaceMetadata":false}),
            )?;
            let state = parse(&after)?;
            if state.id != b
                || !after["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|x| x["isActive"] == true && x["selectedWorkspaceAccountId"] == workspace)
            {
                return Err("切换后身份或工作区未确认，请刷新".into());
            }
            Ok(state)
        })();
        let _ = tx.send(result);
    });
    let result = rx
        .recv_timeout(Duration::from_secs(12))
        .unwrap_or_else(|_| Err("读取超时，请重试".into()));
    for _ in 0..15 {
        if let Ok(Some(_)) = child.try_wait() {
            return result;
        }
        thread::sleep(Duration::from_millis(20))
    }
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn choose(v: &Value, b: &str) -> R<Value> {
    let s = parse(v)?;
    if !s.supported {
        return Err("本机 Codex 未开放多账号切换".into());
    }
    if s.id == b {
        return Err("当前已是目标账号".into());
    }
    let mut found = v["sessions"].as_array().unwrap().iter().filter(|x| {
        x["email"]
            .as_str()
            .is_some_and(|e| digest(&e.trim().to_lowercase()) == b)
    });
    let t = found.next().ok_or("未找到目标登录")?;
    if found.next().is_some() {
        return Err("存在多个匹配登录，请通过官方界面选择".into());
    }
    let ws = t["selectedWorkspaceAccountId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("工作区不明确")?;
    let sid = t["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("登录项不可用")?;
    if !t["workspaces"].as_array().is_some_and(|a| {
        a.iter().any(|w| {
            w["accountId"] == ws && w["canAccessWithSession"] == true && w["isDeactivated"] != true
        })
    }) {
        return Err("目标登录需要重新授权".into());
    }
    Ok(json!({"sessionId":sid,"accountId":ws,"allowBrowserLogin":false}))
}
#[test]
fn switch_checks() {
    let mut v = json!({"sessions":[{"isActive":true,"email":"a@unit.test"},{"email":"b@unit.test","selectedWorkspaceAccountId":"ws","sessionId":"example","workspaces":[{"accountId":"ws","canAccessWithSession":true}]}]});
    let b = digest("b@unit.test");
    assert!(choose(&v, &b).is_err());
    v["supportsChatgptAccountSwitching"] = json!(true);
    assert_eq!(choose(&v, &b).unwrap()["accountId"], "ws");
    assert!(choose(&v, &digest("a@unit.test")).is_err());
    assert!(choose(&v, "missing").is_err());
    v["sessions"][1]["workspaces"][0]["canAccessWithSession"] = json!(false);
    assert!(choose(&v, &b).is_err());
}
#[cfg(test)]
fn compare(s: &State, b: &str) -> &'static str {
    if s.id == b {
        "与基准账号一致"
    } else if s.ids.iter().any(|i| i == b) {
        "账号已变更，基准仍在登录列表中"
    } else {
        "账号已变更，列表未返回基准账号"
    }
}
#[test]
fn compare_roundtrip() {
    let mut s=parse(&json!({"sessions":[{"email":"a@example.test","isActive":true},{"email":"b@example.test","isActive":false}]})).unwrap();
    let b = &digest("b@example.test");
    assert!(compare(&s, b).contains("仍在"));
    s.ids.truncate(1);
    assert!(compare(&s, b).contains("未返回"));
    assert_eq!(compare(&s, &s.id), "与基准账号一致");
    assert!(parse(&json!({"sessions":[]})).is_err());
}
#[test]
fn live() {
    assert!(probe(None).is_ok())
}

type Book = Vec<(String, String, u64)>;
fn load_book() -> R<Book> {
    let path = dir().join("accounts.json");
    if !path.exists() {
        return Ok(fs::read_to_string(baseline())
            .ok()
            .filter(|b| b.len() == 64 && b.chars().all(|c| c.is_ascii_hexdigit()))
            .map(|b| vec![(b, "旧版基准".into(), 0)])
            .unwrap_or_default());
    }
    let a: Book = serde_json::from_slice(&fs::read(path).map_err(|_| "无法读取列表")?)
        .map_err(|_| "列表格式异常")?;
    if a.iter()
        .any(|(k, v, _)| k.len() != 64 || v.chars().count() > 10)
    {
        return Err("列表校验失败".into());
    }
    Ok(a)
}
fn write_book(a: &Book, path: &std::path::Path) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(a)?)?;
    fs::rename(tmp, path)
}
fn save_row(a: &mut Book, s: &State, now: u64) {
    let item = (s.id.clone(), s.label.clone(), now);
    if let Some(row) = a.iter_mut().find(|x| x.0 == s.id) {
        *row = item
    } else {
        a.push(item)
    }
}
fn age(t: u64) -> String {
    if t == 0 {
        return "旧版导入".into();
    }
    let n = now().saturating_sub(t);
    match n {
        0..60 => "刚刚".into(),
        60..3600 => format!("{} 分钟前", n / 60),
        3600..86400 => format!("{} 小时前", n / 3600),
        _ => format!("{} 天前", n / 86400),
    }
}
fn format_tokens(value: u64) -> String {
    if value >= 1_000_000_000 {
        format!("{:.2}B", value as f64 / 1_000_000_000_f64)
    } else if value >= 1_000_000 {
        format!("{:.2}M", value as f64 / 1_000_000_f64)
    } else if value >= 1_000 {
        format!("{:.1}K", value as f64 / 1_000_f64)
    } else {
        value.to_string()
    }
}
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
#[test]
fn book_test() {
    let s = parse(&json!({"sessions":[{"email":"abc@test.invalid","isActive":true}]})).unwrap();
    let mut a = Book::new();
    save_row(&mut a, &s, 1);
    save_row(&mut a, &s, 2);
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].2, 2);
    let path = env::temp_dir().join(format!("sessiondesk-test-{}.json", std::process::id()));
    write_book(&a, &path).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("@"));
    assert_eq!(serde_json::from_slice::<Book>(&bytes).unwrap(), a);
    write_book(&vec![], &path).unwrap();
    fs::remove_file(path).unwrap();
}
fn settings(bytes: &[u8]) -> [bool; 5] {
    let mut prefs = [false, true, true, false, false];
    if let Ok(values) = serde_json::from_slice::<Vec<bool>>(bytes) {
        if matches!(values.len(), 3 | 5) {
            prefs[..values.len()].copy_from_slice(&values);
        }
    }
    prefs
}
#[test]
fn old_settings_never_enable_sending() {
    assert_eq!(
        settings(b"[true,false,true]"),
        [true, false, true, false, false]
    );
    assert_eq!(settings(b"[true,true,true,true]")[3..], [false, false]);
    assert_eq!(settings(b"[true,true,true,true,true]"), [true; 5]);
}
struct Desk {
    notes: notes::Notes,
    speed: speed::Monitor,
    quotas: std::collections::HashMap<String, quota::Entry>,
    quota_rx: Option<mpsc::Receiver<quota::Event>>,
    quota_cancel: Option<mpsc::Sender<()>>,
    quota_worker: Option<thread::JoinHandle<()>>,
    quota_last: Instant,
    quota_pending: bool,
    usages: std::collections::HashMap<String, quota::UsageEntry>,
    add_choice: bool,
    add_choice_opened: Instant,
    transfer_rx: Option<mpsc::Receiver<R<transfer::Outcome>>>,
    transfer_status: Option<String>,
    enroll_rx: Option<mpsc::Receiver<enroll::Event>>,
    enroll_cancel: Option<mpsc::Sender<()>>,
    enroll_worker: Option<thread::JoinHandle<()>>,
    enroll_stage: String,
    enroll_error: Option<String>,
    enroll_cancelling: bool,
    state: Option<State>,
    book: R<Book>,
    emails: std::collections::HashMap<String, String>,
    confirm: Option<String>,
    page: usize,
    stats_page: usize,
    stats_accounts_page: usize,
    saving: bool,
    manual_refresh: bool,
    rx: Option<mpsc::Receiver<R<State>>>,
    logs: Vec<String>,
    start: Instant,
    shot: bool,
    tab: usize,
    prefs: [bool; 5],
    last: Instant,
    notice: Option<(Instant, String)>,
}
fn poll_status(rx: &mpsc::Receiver<R<State>>) -> Option<R<State>> {
    match rx.try_recv() {
        Ok(r) => Some(r),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(mpsc::TryRecvError::Disconnected) => Some(Err("查询意外中断，请刷新重试".into())),
    }
}
#[test]
fn disconnected_worker() {
    let (tx, rx) = mpsc::channel();
    assert!(poll_status(&rx).is_none());
    drop(tx);
    assert!(poll_status(&rx).unwrap().is_err());
}
impl Drop for Desk {
    fn drop(&mut self) {
        if let Some(cancel) = self.quota_cancel.take() {
            let _ = cancel.send(());
        }
        if let Some(worker) = self.quota_worker.take() {
            let _ = worker.join();
        }
        if let Some(cancel) = self.enroll_cancel.take() {
            let _ = cancel.send(());
        }
        if let Some(worker) = self.enroll_worker.take() {
            let _ = worker.join();
        }
    }
}
impl Desk {
    fn refresh_quotas(&mut self, send: bool) {
        if self.quota_rx.is_some() {
            return;
        }
        let ids = self
            .book
            .as_ref()
            .ok()
            .into_iter()
            .flatten()
            .filter(|(id, _, _)| vault::has(id))
            .map(|(id, _, _)| id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            self.quota_pending = false;
            self.quota_last = Instant::now();
            return;
        }
        self.quotas.retain(|id, _| ids.contains(id));
        self.usages.retain(|id, _| ids.contains(id));
        for id in &ids {
            self.usages
                .entry(id.clone())
                .or_insert(quota::UsageEntry {
                    usage: None,
                    error: None,
                    refreshing: false,
                })
                .refreshing = true;
        }
        for id in &ids {
            self.quotas
                .entry(id.clone())
                .or_insert(quota::Entry {
                    snapshot: None,
                    error: None,
                    refreshing: false,
                })
                .refreshing = true;
        }
        let (rx, cancel, worker) = quota::spawn(ids, send);
        self.quota_pending = false;
        self.quota_rx = Some(rx);
        self.quota_cancel = Some(cancel);
        self.quota_worker = Some(worker);
        self.quota_last = Instant::now();
    }
    fn poll_quotas(&mut self, ctx: &Context) {
        let mut events = if let Some(rx) = &self.quota_rx {
            ctx.request_repaint_after(Duration::from_millis(80));
            rx.try_iter().collect::<Vec<_>>()
        } else {
            return;
        };
        if events.is_empty()
            && self
                .quota_worker
                .as_ref()
                .is_some_and(|worker| worker.is_finished())
        {
            if let Some(worker) = self.quota_worker.take() {
                let _ = worker.join();
            }
            if let Some(rx) = &self.quota_rx {
                events.extend(rx.try_iter());
            }
            if events.is_empty() {
                events.push(quota::Event::Done);
            }
        }
        for event in events {
            match event {
                quota::Event::Result(id, result) => {
                    if let Ok(snapshot) = &result {
                        if let Some(m) = &snapshot.kickoff {
                            if let Some((_, label, _)) = self
                                .book
                                .as_ref()
                                .ok()
                                .and_then(|b| b.iter().find(|x| x.0 == id))
                            {
                                self.log(&format!("{label} · {m}"));
                            }
                        }
                    }
                    let entry = self.quotas.entry(id).or_insert(quota::Entry {
                        snapshot: None,
                        error: None,
                        refreshing: false,
                    });
                    entry.refreshing = false;
                    match result {
                        Ok(snapshot) => {
                            entry.snapshot = Some(snapshot);
                            entry.error = None;
                        }
                        Err(error) => entry.error = Some(error),
                    }
                }
                quota::Event::Usage(id, result) => {
                    let entry = self.usages.entry(id).or_insert(quota::UsageEntry {
                        usage: None,
                        error: None,
                        refreshing: false,
                    });
                    entry.refreshing = false;
                    match result {
                        Ok(usage) => {
                            entry.usage = Some(usage);
                            entry.error = None;
                        }
                        Err(error) => entry.error = Some(error),
                    }
                }
                quota::Event::Done => {
                    self.quota_rx = None;
                    self.quota_cancel = None;
                    self.quota_last = Instant::now();
                    if let Some(worker) = self.quota_worker.take() {
                        let _ = worker.join();
                    }
                    for entry in self.quotas.values_mut() {
                        if entry.refreshing {
                            entry.refreshing = false;
                            entry.error = Some("额度查询中断，请刷新".into());
                        }
                    }
                    for entry in self.usages.values_mut() {
                        if entry.refreshing {
                            entry.refreshing = false;
                            entry.error = Some("Token 查询中断，请刷新".into());
                        }
                    }
                }
            }
        }
    }
    fn start_transfer(&mut self, id: Option<String>) {
        if self.rx.is_some() || self.enroll_rx.is_some() || self.transfer_rx.is_some() {
            self.notify("已有操作进行中，请稍后重试。");
            return;
        }
        self.enroll_error = None;
        self.transfer_status = Some(
            if id.is_some() {
                "请选择凭证导出位置"
            } else {
                "请选择要导入的凭证文件"
            }
            .into(),
        );
        self.transfer_rx = Some(if let Some(id) = id {
            transfer::export(id)
        } else {
            transfer::import()
        });
    }
    fn poll_transfer(&mut self, ctx: &Context) {
        let result = if let Some(rx) = &self.transfer_rx {
            ctx.request_repaint_after(Duration::from_millis(60));
            match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("导入导出意外结束，请重试".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            }
        } else {
            None
        };
        if let Some(result) = result {
            self.transfer_rx = None;
            let message = match result {
                Ok(transfer::Outcome::Cancelled) => {
                    self.transfer_status = None;
                    return;
                }
                Ok(transfer::Outcome::Exported(path)) => format!("凭证已导出到 {}", path.display()),
                Ok(transfer::Outcome::Imported(account)) => {
                    self.book = load_book();
                    self.emails
                        .insert(account.id.clone(), account.email.clone());
                    self.page = self
                        .book
                        .as_ref()
                        .ok()
                        .and_then(|book| book.iter().position(|row| row.0 == account.id))
                        .unwrap_or(0)
                        / PAGE_SIZE;
                    self.tab = 0;
                    self.quota_pending = true;
                    format!("{} 已导入，可在列表中切换使用", account.email)
                }
                Err(error) => error,
            };
            self.log(&message);
            self.transfer_status = Some(message);
        }
    }
    fn add_account_dialog(&mut self, ctx: &Context) {
        if !self.add_choice {
            return;
        }
        let mut choice = None;
        let mut dismiss = false;
        let modal = Modal::new(Id::new("add-account-choice"))
            .backdrop_color(Color32::from_black_alpha(170))
            .frame(
                Frame::NONE
                    .fill(col(0x1d1e24))
                    .stroke(Stroke::new(1_f32, col(0x353640)))
                    .corner_radius(16)
                    .inner_margin(24),
            )
            .show(ctx, |ui| {
                ui.set_width(424.);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("添加账号")
                            .font(font(20., true))
                            .color(col(0xf2f2f6)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (r, response) = ui.allocate_exact_size(vec2(48., 27.), Sense::click());
                        let hover = ctx.animate_bool_with_time(
                            Id::new("add-close-hover"),
                            response.hovered(),
                            0.14,
                        );
                        if hover > 0. {
                            ui.painter().rect_filled(
                                r,
                                6,
                                Color32::from_white_alpha((hover * 20.) as u8),
                            );
                        }
                        let color = Color32::from_rgb(
                            (170. + 85. * hover) as u8,
                            (170. + 85. * hover) as u8,
                            (182. + 73. * hover) as u8,
                        );
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            "关闭",
                            font(12., false),
                            color,
                        );
                        if response.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        dismiss = response.clicked();
                    });
                });
                ui.add_space(8.);
                ui.label(
                    RichText::new("请选择添加方式")
                        .font(font(13., false))
                        .color(col(0xaaaab6)),
                );
                ui.add_space(20.);
                let current = self
                    .state
                    .as_ref()
                    .map(|s| s.email.as_str())
                    .unwrap_or("读取并保存当前 Codex 的登录状态");
                for (i, title, subtitle) in [
                    (0, "保存当前登录账号", current),
                    (
                        1,
                        "从浏览器登录新账号",
                        "提前登录其他账号，保存后继续使用当前账号",
                    ),
                ] {
                    let (r, response) = ui.allocate_exact_size(vec2(424., 82.), Sense::click());
                    let c = if response.is_pointer_button_down_on() {
                        0x3d3e49
                    } else if response.hovered() {
                        0x30313c
                    } else {
                        0x25262f
                    };
                    ui.painter().rect(
                        r,
                        10,
                        col(c),
                        Stroke::new(
                            1_f32,
                            col(if response.hovered() {
                                0x626372
                            } else {
                                0x393a46
                            }),
                        ),
                        StrokeKind::Inside,
                    );
                    ui.painter().text(
                        r.min + vec2(18., 25.),
                        Align2::LEFT_CENTER,
                        title,
                        font(15., true),
                        col(0xf2f2f6),
                    );
                    ui.painter().text(
                        r.min + vec2(18., 55.),
                        Align2::LEFT_CENTER,
                        subtitle,
                        font(12., false),
                        col(0xaaaab6),
                    );
                    if response.clicked() {
                        choice = Some(i);
                    }
                    ui.add_space(12.);
                }
                ui.add_space(2.);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("添加后可在列表中切换账号。")
                            .font(font(12., false))
                            .color(col(0x888995)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Button::new(RichText::new("导入凭证").font(font(13., false)))
                                    .min_size(vec2(104., 32.))
                                    .corner_radius(7),
                            )
                            .clicked()
                        {
                            choice = Some(2);
                        }
                    });
                });
            });
        if dismiss
            || (self.add_choice_opened.elapsed() > Duration::from_millis(220)
                && modal.should_close())
        {
            self.add_choice = false;
        }
        if let Some(choice) = choice {
            self.add_choice = false;
            if self.rx.is_some() || self.enroll_rx.is_some() || self.transfer_rx.is_some() {
                self.notify("已有操作进行中，请稍后重试。");
                return;
            }
            self.tab = 0;
            if choice == 0 {
                self.saving = true;
                self.manual_refresh = false;
                self.notify("正在保存当前登录账号…");
                self.refresh(None, false);
            } else if choice == 1 {
                self.start_enroll(None);
            } else {
                self.start_transfer(None);
            }
        }
    }
    fn start_enroll(&mut self, target: Option<String>) {
        if self.rx.is_some() || self.enroll_rx.is_some() {
            return;
        }
        let (rx, cancel, worker) = enroll::spawn(target);
        self.enroll_rx = Some(rx);
        self.enroll_cancel = Some(cancel);
        self.enroll_worker = Some(worker);
        self.enroll_stage = "正在创建独立登录环境".into();
        self.enroll_error = None;
        self.enroll_cancelling = false;
        self.notice = None;
        self.confirm = None;
        self.tab = 0;
        self.log("开始添加账号，当前 Codex 保持使用中。");
    }
    fn poll_enroll(&mut self, ctx: &Context) {
        let mut events = if let Some(rx) = &self.enroll_rx {
            ctx.request_repaint_after(Duration::from_millis(60));
            rx.try_iter().collect::<Vec<_>>()
        } else {
            return;
        };
        if events.is_empty()
            && self
                .enroll_worker
                .as_ref()
                .is_some_and(|worker| worker.is_finished())
        {
            if let Some(worker) = self.enroll_worker.take() {
                let _ = worker.join();
            }
            if let Some(rx) = &self.enroll_rx {
                events.extend(rx.try_iter());
            }
            if events.is_empty() {
                self.enroll_rx = None;
                self.enroll_cancel = None;
                self.notify("添加账号意外结束，当前 Codex 未切换，请重试。");
                return;
            }
        }
        for event in events {
            match event {
                enroll::Event::Progress(stage) => {
                    self.enroll_stage = stage.into();
                    self.log(stage);
                }
                enroll::Event::Finished(result) => {
                    self.enroll_rx = None;
                    self.enroll_cancel = None;
                    if let Some(worker) = self.enroll_worker.take() {
                        let _ = worker.join();
                    }
                    match result {
                        Ok(account) => {
                            self.emails
                                .insert(account.id.clone(), account.email.clone());
                            if let Ok(mut book) = self.book.clone() {
                                save_row(&mut book, &account, now());
                                self.page =
                                    book.iter().position(|row| row.0 == account.id).unwrap_or(0)
                                        / PAGE_SIZE;
                                self.commit(book, "新账号已保存，当前 Codex 保持使用中。");
                            } else {
                                self.notify("凭证已加密保存，但账号列表不可读，请检查后重试。");
                            }
                        }
                        Err(error) => {
                            self.enroll_error = Some(error.clone());
                            self.notify(&error);
                        }
                    }
                }
            }
        }
    }
    fn notify(&mut self, msg: &str) {
        self.log(msg);
        if self.prefs[1] || msg.contains("失败") || msg.contains("不可读") {
            self.notice = Some((Instant::now(), msg.to_owned()));
        } else {
            self.notice = None;
        }
    }
    fn commit(&mut self, a: Book, msg: &str) {
        if self.book.is_err() {
            self.notify("列表不可读，已停止保存");
            return;
        }
        let disk = load_book();
        if disk != self.book {
            self.book = disk;
            self.confirm = None;
            self.notice = Some((Instant::now(), "列表有变化，已重新读取，请重试。".into()));
            self.log("列表变更，已取消本次写入。");
            return;
        }
        if write_book(&a, &dir().join("accounts.json")).is_ok() {
            self.book = Ok(a);
            self.quota_pending = true;
            self.notify(msg)
        } else {
            self.notify("保存失败，请检查文件权限")
        }
    }

    fn log(&mut self, t: &str) {
        let n = self.start.elapsed().as_secs();
        self.logs
            .push(format!("{:02}:{:02}     {}", n / 60, n % 60, t));
        if self.logs.len() > 12 {
            self.logs.remove(0);
        }
    }
    fn refresh(&mut self, target: Option<String>, send: bool) {
        if target.is_none() {
            self.refresh_quotas(send);
        } else {
            self.quota_pending = true;
        }
        let (tx, rx) = mpsc::channel();
        self.last = Instant::now();
        self.rx = Some(rx);
        if target.is_some() {
            self.state = None;
        }
        thread::spawn(move || {
            let verify = target.clone();
            let result = (if let Some(ref id) = target {
                vault::switch(id)
            } else {
                probe(None)
            })
            .and_then(|s| {
                if let Some(b) = verify {
                    let check = probe(None)?;
                    if check.id == b {
                        Ok(check)
                    } else {
                        Err("新进程未确认目标账号，请在客户端检查".into())
                    }
                } else {
                    Ok(s)
                }
            });
            let _ = tx.send(result);
        });
    }
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert(
            "bundled-cjk".into(),
            FontData::from_static(include_bytes!("../assets/SessionDeskCJK.ttf")).into(),
        );
        for (name, path) in [("regular", "msyh.ttc"), ("bold", "msyhbd.ttc")] {
            let mut family = vec![];
            if let Ok(f) = fs::read(
                PathBuf::from(env::var_os("WINDIR").unwrap_or("C:/Windows".into()))
                    .join("Fonts")
                    .join(path),
            )
            .and_then(|f| {
                if env::args().any(|a| a == "--font-fallback") {
                    Err(std::io::ErrorKind::NotFound.into())
                } else {
                    Ok(f)
                }
            }) {
                fonts
                    .font_data
                    .insert(name.into(), FontData::from_owned(f).into());
                family.push(name.into());
            }
            family.push("bundled-cjk".into());
            family.extend(
                fonts
                    .families
                    .get(&FontFamily::Proportional)
                    .cloned()
                    .unwrap_or_default(),
            );
            fonts.families.insert(FontFamily::Name(name.into()), family);
        }
        cc.egui_ctx.set_fonts(fonts);
        cc.egui_ctx.set_visuals(Visuals::dark());
        let book = load_book();
        let emails = book
            .as_ref()
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|(id, _, _)| vault::saved_email(id).map(|email| (id.clone(), email)))
            .collect();
        let mut app = Self {
            notes: notes::Notes::load(),
            speed: Default::default(),
            quotas: quota::empty_entries(),
            quota_rx: None,
            quota_cancel: None,
            quota_worker: None,
            quota_last: Instant::now(),
            quota_pending: false,
            usages: quota::empty_usage_entries(),
            add_choice: env::args().any(|a| a == "--show-add-dialog"),
            add_choice_opened: Instant::now(),
            transfer_rx: None,
            transfer_status: None,
            enroll_rx: None,
            enroll_cancel: None,
            enroll_worker: None,
            enroll_stage: String::new(),
            enroll_error: None,
            enroll_cancelling: false,
            state: None,
            book,
            emails,
            confirm: None,
            page: 0,
            stats_page: 0,
            stats_accounts_page: 0,
            saving: false,
            manual_refresh: false,
            rx: None,
            logs: vec![],
            start: Instant::now(),
            shot: false,
            tab: env::args()
                .find_map(|a| {
                    a.strip_prefix("--tab=")
                        .and_then(|x| x.parse::<usize>().ok())
                })
                .unwrap_or(0)
                .min(3),
            prefs: fs::read(dir().join("display.json"))
                .ok()
                .map(|bytes| settings(&bytes))
                .unwrap_or_else(|| settings(&[])),
            last: Instant::now(),
            notice: None,
        };
        app.log("已启动本机账号管理。");
        app.refresh(None, false);
        app
    }
}
fn col(x: u32) -> Color32 {
    Color32::from_rgb((x >> 16) as u8, (x >> 8) as u8, x as u8)
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}
fn font(n: f32, b: bool) -> FontId {
    FontId::new(
        n,
        FontFamily::Name(if b { "bold" } else { "regular" }.into()),
    )
}
impl eframe::App for Desk {
    fn update(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        update_corners(frame);
        self.speed.poll(ctx);
        self.poll_quotas(ctx);
        ctx.request_repaint_after(Duration::from_secs(60));
        if (self.quota_pending || self.quota_last.elapsed() >= Duration::from_secs(300))
            && self.rx.is_none()
            && self.enroll_rx.is_none()
            && self.transfer_rx.is_none()
        {
            self.refresh_quotas(false);
        }
        self.poll_transfer(ctx);
        self.poll_enroll(ctx);
        if self.rx.is_some() {
            if let Some(stage) = vault::latest_stage() {
                if self.logs.last().is_none_or(|line| !line.ends_with(&stage)) {
                    self.log(&stage);
                    self.notice = Some((Instant::now(), stage));
                }
            }
        }
        if let Some(rx) = &self.rx {
            ctx.request_repaint_after(Duration::from_millis(60));
            if let Some(res) = poll_status(rx) {
                self.rx = None;
                match res {
                    Ok(s) => {
                        self.emails.insert(s.id.clone(), s.email.clone());
                        if self.saving {
                            if let Ok(mut a) = self.book.clone() {
                                if let Err(e) = vault::save(&s.id) {
                                    self.saving = false;
                                    self.notify(&e);
                                    self.state = Some(s);
                                    return;
                                }
                                let exists = a.iter().any(|x| x.0 == s.id);
                                save_row(&mut a, &s, now());
                                self.page =
                                    a.iter().position(|x| x.0 == s.id).unwrap_or(0) / PAGE_SIZE;
                                self.commit(
                                    a,
                                    &format!(
                                        "{}  {}",
                                        s.label,
                                        if exists {
                                            "账号和登录状态已更新"
                                        } else {
                                            "账号和登录状态已保存"
                                        }
                                    ),
                                )
                            }
                        } else {
                            self.log(&format!(
                                "当前账号 {}    ·    Codex 返回 {} 个登录项",
                                s.label,
                                s.ids.len()
                            ));
                        }
                        self.saving = false;
                        if self.manual_refresh {
                            self.notify("账号状态已刷新");
                        }
                        self.state = Some(s)
                    }
                    Err(e) => {
                        self.state = None;
                        self.saving = false;
                        self.log(&e);
                        vault::event(&format!("操作失败：{e}"));
                        self.notice = Some((Instant::now(), e))
                    }
                }
            }
        }
        CentralPanel::default()
            .frame(Frame::NONE.fill(col(0x19191f)))
            .show(ctx, |ui| {
                let width = ui.max_rect().width();
                let offset = vec2(((width - 1040.) / 2.).max(0.), 27.);
                let p = ui.painter().clone();
                let white = 0xf2f2f6;
                let mid = 0xaaaab6;
                let dim = 0x888995;
                let dark = 0x0c0d11;
                let line = 0x24252b;
                let fill = |x, y, w, h, r: u8, c| {
                    p.rect_filled(rect(x, y, w, h), r, col(c));
                };
                let text = |x, y, t: &str, n, b, c| {
                    p.text(pos2(x, y), Align2::LEFT_CENTER, t, font(n, b), col(c));
                };
                let center = |x, y, t: &str, n, b, c| {
                    p.text(pos2(x, y), Align2::CENTER_CENTER, t, font(n, b), col(c));
                };
                let hit = |ui: &mut Ui, r: Rect, enabled: bool, tip: &str| {
                    let a = ui.interact(
                        r.translate(offset),
                        Id::new((r.left() as i32, r.top() as i32)),
                        if enabled {
                            Sense::click()
                        } else {
                            Sense::hover()
                        },
                    );
                    if a.hovered() && enabled {
                        ctx.set_cursor_icon(CursorIcon::PointingHand)
                    }
                    let state = (
                        enabled && a.clicked(),
                        enabled && (a.hovered() || a.has_focus()),
                        a.is_pointer_button_down_on(),
                    );
                    if !tip.is_empty() {
                        a.on_hover_text(RichText::new(tip).font(font(13., false)));
                    }
                    state
                };
                let btn = |ui: &mut Ui, x, y, w, t: &str, mode: i32, ok: bool| {
                    let (clicked, h, d) = hit(ui, rect(x, y - 15., w, 30.), ok, "");
                    fill(
                        x,
                        y - 15.,
                        w,
                        30.,
                        7,
                        if !ok {
                            0x1d1e24
                        } else if d {
                            0x82828d
                        } else if mode == 1 {
                            if h { 0xffffff } else { 0xe3e3ea }
                        } else if mode == 2 && h {
                            0x502934
                        } else if h {
                            0x383941
                        } else {
                            0x23242b
                        },
                    );
                    center(
                        x + w / 2.,
                        y,
                        t,
                        13.,
                        false,
                        if !ok {
                            dim
                        } else if mode == 1 {
                            dark
                        } else if mode == 2 {
                            0xffaaaa
                        } else {
                            white
                        },
                    );
                    clicked
                };
                let toggle = |ui: &mut Ui, y, on: bool, ok, tip: &str| {
                    let r = rect(924., y - 12., 46., 24.);
                    let (click, h, _) = hit(ui, r, ok, tip);
                    let v = ctx.animate_bool_with_time(
                        Id::new(("slide", self.tab, y as i32)),
                        on,
                        0.14,
                    );
                    fill(
                        924.,
                        y - 12.,
                        46.,
                        24.,
                        12,
                        if on {
                            0xe6e6ee
                        } else if h {
                            0x474851
                        } else {
                            0x303137
                        },
                    );
                    p.circle_filled(
                        pos2(936. + 22. * v, y),
                        9.,
                        col(if on {
                            0x17181e
                        } else if ok {
                            white
                        } else {
                            0x84858e
                        }),
                    );
                    click
                };
                fill(13., 14., 57., 680., 19, 0x111218);
                fill(83., 14., 944., 680., 20, dark);
                fill(83., 14., 944., 90., 20, 0x1d1e24);
                let mut mesh = Mesh::default();
                for (x, y, c) in [
                    (83., 45., 0x1d1e24),
                    (1027., 45., 0x1d1e24),
                    (1027., 145., dark),
                    (83., 145., dark),
                ] {
                    mesh.colored_vertex(pos2(x, y), col(c))
                }
                mesh.add_triangle(0, 1, 2);
                mesh.add_triangle(0, 2, 3);
                p.add(Shape::mesh(mesh));
                if let Some((start, msg)) = &self.notice {
                    let elapsed = start.elapsed();
                    if elapsed < Duration::from_millis(3600) {
                        fill(349., 633., 412., 34., 8, 0x34343e);
                        center(555., 650., msg, 13., true, white);
                        ctx.request_repaint_after(Duration::from_millis(3600) - elapsed);
                    }
                }

                let busy =
                    self.rx.is_some() || self.enroll_rx.is_some() || self.transfer_rx.is_some();
                if self.enroll_rx.is_some() {
                    fill(114., 628., 880., 45., 8, 0x292a32);
                    text(130., 650., &self.enroll_stage, 13., false, white);
                    if btn(
                        ui,
                        878.,
                        650.,
                        100.,
                        if self.enroll_cancelling {
                            "正在取消"
                        } else {
                            "取消添加"
                        },
                        0,
                        !self.enroll_cancelling,
                    ) {
                        if let Some(cancel) = &self.enroll_cancel {
                            let _ = cancel.send(());
                        }
                        self.enroll_stage = "正在取消添加账号…".into();
                        self.enroll_cancelling = true;
                    }
                } else if let Some(error) = self.enroll_error.clone() {
                    fill(114., 610., 880., 65., 8, 0x292a32);
                    let galley = p.layout(error, font(12., false), col(0xffc8c8), 565.);
                    p.galley(pos2(130., 623.), galley, col(0xffc8c8));
                    if btn(ui, 878., 642., 100., "知道了", 0, true) {
                        self.enroll_error = None;
                    }
                } else if let Some(message) = self.transfer_status.clone() {
                    fill(114., 610., 880., 65., 8, 0x292a32);
                    let galley = p.layout(message, font(12., false), col(0xdddded), 565.);
                    p.galley(pos2(130., 623.), galley, col(0xdddded));
                    if self.transfer_rx.is_none() && btn(ui, 878., 642., 100., "知道了", 0, true)
                    {
                        self.transfer_status = None;
                    }
                }
                let state = self.state.as_ref();
                let ready = state.is_some_and(|s| s.supported);
                let book = self.book.as_ref().cloned().unwrap_or_default();

                let checking=busy||self.quota_rx.is_some();
                let (manual, over, down) = hit(
                    ui,
                    rect(20., 336., 43., 42.),
                    !checking,
                    if checking {
                        "正在刷新…"
                    } else if self.prefs[3] {
                        "刷新并向符合条件的满额账号发送短消息"
                    } else {
                        "刷新账号状态和额度"
                    },
                );
                let mut refresh = manual;
                if over || checking {
                    fill(
                        21.,
                        337.,
                        41.,
                        40.,
                        12,
                        if down { 0x41414c } else { 0x292a32 },
                    )
                }
                let pen = Stroke::new(1.55_f32, col(if over || checking { white } else { mid }));
                let turn = if checking {
                    ctx.request_repaint_after(Duration::from_millis(16));
                    self.last.elapsed().as_secs_f32() * 5.5
                } else {
                    0.
                };
                let origin = pos2(41.5, 357.);
                for start in [turn + 0.12, turn + std::f32::consts::PI + 0.12] {
                    let point = |angle: f32| origin + Vec2::angled(angle) * 8.25;
                    p.add(Shape::line(
                        (0..=24).map(|i| point(start + i as f32 * 0.102)).collect(),
                        pen,
                    ));
                    let end = start + 24. * 0.102;
                    let v = Vec2::angled(end);
                    let tip = point(end);
                    let back = tip - vec2(-v.y, v.x) * 3.8;
                    p.add(Shape::line(vec![back - v * 3., tip, back + v * 3.], pen));
                }

                let mut save = false;
                let mut remove = None;
                let mut switch = None;
                let mut login_request = None;
                let mut export_request = None;
                let mut tab = self.tab;
                let (add, hover, pressed) = hit(
                    ui,
                    rect(20., 24., 44., 44.),
                    true,
                    "添加账号：选择保存当前账号或浏览器登录",
                );
                if hover {
                    fill(
                        20.,
                        24.,
                        44.,
                        44.,
                        12,
                        if pressed { 0x4c4c59 } else { 0x303039 },
                    )
                }
                if add && !busy && self.book.is_ok() {
                    tab = 0;
                }
                let st = Stroke::new(1.6_f32, col(if busy { dim } else { white }));
                p.circle_stroke(pos2(42., 46.), 11., st);
                p.line_segment([pos2(37., 46.), pos2(47., 46.)], st);
                p.line_segment([pos2(42., 41.), pos2(42., 51.)], st);
                for (i, t) in ["账号列表", "切换设置", "操作记录", "Token 统计"]
                    .iter()
                    .enumerate()
                {
                    let y = 117. + i as f32 * 60.;
                    let (c, h, _) = hit(ui, rect(20., y - 21., 43., 42.), true, t);
                    if c {
                        tab = i
                    }
                    if self.tab == i || h {
                        fill(21., y - 20., 41., 40., 12, 0x292a32)
                    }
                    if self.tab == i {
                        fill(14., y - 9., 3., 18., 2, white)
                    }
                    let pen = Stroke::new(1.45_f32, col(if self.tab == i { white } else { dim }));
                    if i == 0 {
                        p.circle_stroke(pos2(41.5, y - 4.), 4., pen);
                        p.add(Shape::line(
                            (0..=20)
                                .map(|k| {
                                    let a = k as f32 / 20. * std::f32::consts::PI;
                                    pos2(41.5 + 8. * a.cos(), y + 8. - 5. * a.sin())
                                })
                                .collect(),
                            pen,
                        ));
                    } else if i == 1 {
                        for k in 0..3 {
                            let a = y - 6. + k as f32 * 6.;
                            p.line_segment([pos2(33., a), pos2(50., a)], pen);
                            p.circle_filled(
                                pos2(if k == 1 { 45. } else { 38. }, a),
                                2.4,
                                pen.color,
                            );
                        }
                    } else if i == 2 {
                        p.circle_stroke(pos2(41.5, y), 8., pen);
                        p.add(Shape::line(
                            vec![pos2(41.5, y - 5.), pos2(41.5, y), pos2(45., y + 2.)],
                            pen,
                        ));
                    } else {
                        p.line_segment([pos2(34., y + 7.), pos2(34., y - 7.)], pen);
                        p.line_segment([pos2(34., y + 7.), pos2(50., y + 7.)], pen);
                        for k in 0..3 {
                            let h = 5. + k as f32 * 4.;
                            p.rect_filled(
                                rect(37. + k as f32 * 4.5, y + 7. - h, 2.8, h),
                                1,
                                pen.color,
                            );
                        }
                    }
                }
                center(42., 639., env!("CARGO_PKG_VERSION"), 11., false, dim);
                let pages = book.len().div_ceil(PAGE_SIZE).max(1);
                self.page = self.page.min(pages - 1);
                let mut prefs = self.prefs;
                if self.tab == 0 {
                    text(115., 43., "当前登录", 12., false, mid);
                    text(
                        115.,
                        70.,
                        &state
                            .map(|s| format!("{}     ·     ChatGPT", s.label))
                            .unwrap_or(if busy {
                                "读取中…".into()
                            } else {
                                "未确认登录".into()
                            }),
                        17.,
                        true,
                        white,
                    );
                    if state.is_some_and(|a| book.iter().any(|x| x.0 == a.id)) {
                        text(902., 58., "已在列表中", 13., false, mid);
                    } else {
                        save |= btn(
                            ui,
                            864.,
                            58.,
                            130.,
                            "保存当前账号",
                            1,
                            !busy && state.is_some() && self.book.is_ok(),
                        );
                    }
                    fill(113., 97., 881., 1., 0, line);
                    text(
                        114.,
                        118.,
                        &format!("已保存账号    /    {}", book.len()),
                        12.,
                        false,
                        mid,
                    );
                    text(921., 118., "切换", 12., false, mid);
                    if pages > 1 {
                        if btn(ui, 475., 118., 66., "上一页", 0, self.page > 0) {
                            self.confirm = None;
                            self.page -= 1
                        }
                        center(
                            572.,
                            118.,
                            &format!("{} / {}", self.page + 1, pages),
                            12.,
                            false,
                            mid,
                        );
                        if btn(ui, 605., 118., 66., "下一页", 0, self.page + 1 < pages) {
                            self.confirm = None;
                            self.page += 1
                        }
                    }
                    for i in 0..PAGE_SIZE {
                        let idx = self.page * PAGE_SIZE + i;
                        let y = 166. + i as f32 * 76.;
                        let Some((id, name, stamp)) = book.get(idx) else {
                            continue;
                        };
                        let current = state.is_some_and(|s| s.id == *id);
                        let listed = vault::has(id);
                        if current {
                            fill(110., y - 27., 887., 66., 9, 0x191a20);
                            fill(111., y - 10., 3., 20., 2, white)
                        }
                        center(140., y, &format!("{:02}", idx + 1), 12., false, mid);
                        self.notes.row(ui, &p, offset, id, self.emails.get(id).unwrap_or(name), y);
                        let caption = if current {
                            state.unwrap().label.as_str()
                        } else {
                            name
                        };
                        text(
                            171.,
                            y - 13.,
                            &format!(
                                "{}     ·     {}",
                                caption,
                                if current {
                                    "当前使用"
                                } else if listed {
                                    "已保存登录状态"
                                } else if busy {
                                    "检查中"
                                } else {
                                    "需登录后保存一次"
                                }
                            ),
                            14.,
                            true,
                            white,
                        );
                        text(
                            171.,
                            y + 6.,
                            &format!(
                                "{}      {}",
                                self.emails
                                    .get(id)
                                    .map(String::as_str)
                                    .unwrap_or("登录后显示完整邮箱"),
                                if !self.prefs[2] {
                                    String::new()
                                } else if *stamp == 0 {
                                    "旧版导入".into()
                                } else {
                                    format!("{}保存", age(*stamp))
                                }
                            ),
                            11.5,
                            false,
                            dim,
                        );
                        let quota_entry = self.quotas.get(id);
                        let (quota_text, quota_color, quota_tip) = if let Some(entry) = quota_entry
                        {
                            if let Some(snapshot) = &entry.snapshot {
                                let stale = if entry.error.is_some() {
                                    " · 上次值"
                                } else if entry.refreshing {
                                    " · 刷新中"
                                } else {
                                    ""
                                };
                                let error = entry
                                    .error
                                    .as_ref()
                                    .map(|e| format!("\n刷新失败：{e}"))
                                    .unwrap_or_default();
                                (
                                    format!("{}{}{}", snapshot.summary(), stale, snapshot.kickoff.as_deref().map(|m|format!(" · {m}")).unwrap_or_default()),
                                    if entry.error.is_some() {
                                        0xc9b887
                                    } else if snapshot.low() {
                                        0xffbc7a
                                    } else {
                                        0xa8c8ba
                                    },
                                    format!("{}{}{}", snapshot.tooltip(), snapshot.kickoff.as_deref().map(|m|format!("\n{m}")).unwrap_or_default(), error),
                                )
                            } else if let Some(error) = &entry.error {
                                ("额度：暂不可用".into(), 0xc9b887, error.clone())
                            } else {
                                (
                                    "正在读取额度…".into(),
                                    dim,
                                    "独立查询此账号，不切换当前 Codex".into(),
                                )
                            }
                        } else if listed {
                            (
                                "额度：等待查询".into(),
                                dim,
                                "点击左侧刷新图标查询额度".into(),
                            )
                        } else {
                            (
                                "额度：需先保存登录状态".into(),
                                dim,
                                "保存或预登录后可查询".into(),
                            )
                        };
                        // Keep quota text and token totals in separate bounded columns.
                        let quota_painter = p.with_clip_rect(rect(171., y + 16., 330., 20.));
                        quota_painter.text(
                            pos2(171., y + 25.),
                            Align2::LEFT_CENTER,
                            &quota_text,
                            font(10.5, false),
                            col(quota_color),
                        );
                        let credits = quota_entry
                            .and_then(|entry| entry.snapshot.as_ref())
                            .map(|snapshot| snapshot.credits_label())
                            .unwrap_or_else(|| "积分：未返回".into());
                        let usage_entry = self.usages.get(id);
                        let token_label = usage_entry
                            .map(|entry| entry.amount_label())
                            .unwrap_or_else(|| "待查询".into());
                        let token_text = format!("{}    ·    Token {}", credits, token_label);
                        p.with_clip_rect(rect(666., y + 16., 320., 20.)).text(
                            pos2(666., y + 25.),
                            Align2::LEFT_CENTER,
                            &token_text,
                            font(10.5, false),
                            col(dim),
                        );
                        ui.interact(
                            rect(168., y + 16., 335., 23.).translate(offset),
                            Id::new(("quota-hint", id)),
                            Sense::hover(),
                        )
                        .on_hover_text(RichText::new(&quota_tip).font(font(12., false)));
                        let token_tip = usage_entry
                            .map(|entry| entry.tooltip())
                            .unwrap_or_else(|| "尚未查询该账号 Token 用量".into());
                        ui.interact(
                            rect(666., y + 16., 320., 23.).translate(offset),
                            Id::new(("token-hint", id)),
                            Sense::hover(),
                        )
                        .on_hover_text(
                            RichText::new(format!("{credits}\n{token_tip}")).font(font(12., false)),
                        );
                        if current {
                            save |= btn(ui, 737., y, 66., "保存", 0, !busy)
                        } else if btn(ui, 737., y, 66., "预登录", 0, !busy) {
                            login_request = Some((id.clone(), name.clone()));
                        }
                        if btn(ui, 666., y, 60., "导出", 0, !busy && listed) {
                            export_request = Some(id.clone());
                        }
                        let ask = self.confirm.as_ref() == Some(id);
                        if btn(
                            ui,
                            814.,
                            y,
                            86.,
                            if ask { "确认删除" } else { "删除" },
                            2,
                            !busy,
                        ) {
                            if ask {
                                remove = Some(idx);
                                self.confirm = None
                            } else {
                                self.confirm = Some(id.clone())
                            }
                        }
                        if !current && !listed {
                            if btn(ui, 910., y, 78., "登录", 1, !busy) {
                                login_request = Some((id.clone(), name.clone()));
                            }
                        } else if toggle(
                            ui,
                            y,
                            current,
                            !current && !busy,
                            if current {
                                "当前登录账号"
                            } else {
                                "恢复登录状态并重启 Codex"
                            },
                        ) {
                            switch = Some(id.clone())
                        }
                    }
                    if book.is_empty() {
                        center(553., 344., "还没有保存账号", 15., true, mid);
                        center(
                            553.,
                            374.,
                            "点击左上角 ＋，提前登录下一个账号",
                            13.,
                            false,
                            dim,
                        );
                    }
                } else if self.tab == 1 {
                    text(114., 47., "显示与刷新", 13., true, mid);
                    for (i, (title, desc)) in [
                        (
                            "定时刷新",
                            "每 60 秒刷新账号和额度；关闭时额度每 5 分钟更新",
                        ),
                        ("显示操作提示", "保存或删除后，在底部短暂提示结果"),
                        ("显示保存时间", "在账号标识旁显示上次保存时间"),
                        ("手动刷新时尝试启动 5 小时窗口", "给符合条件的满额账号各发一条短消息，会消耗额度。每个账号 5 小时内最多尝试一次。"),
                        ("定时刷新时也发送", "需同时开启定时刷新和上方开关。启动程序、添加账号、切换和默认后台查询只读取额度。"),
                    ]
                    .iter()
                    .enumerate()
                    {
                        let y = 105. + i as f32 * 84.;
                        text(131., y - 10., title, 15., true, white);
                        text(131., y + 14., desc, 12., false, mid);
                        if toggle(ui, y, prefs[i], true, title) {
                            prefs[i] = !prefs[i]
                        }
                        fill(114., y + 42., 878., 1., 0, line);
                    }
                    text(
                        130.,
                        523.,
                        "加号提前登录账号；点击切换开关时才会重启 Codex。",
                        13.,
                        false,
                        mid,
                    );
                } else if self.tab == 2 {
                    text(114., 46., "本次运行  /  最近 12 条", 13., true, mid);
                    for (i, l) in self.logs.iter().rev().take(12).enumerate() {
                        text(131., 85. + i as f32 * 30., l, 13., false, white)
                    }
                } else {
                    let daily = stats::daily(&book, &self.usages);
                    let summary = stats::summary(&book, &self.usages);
                    text(114., 46., "Token 用量统计", 13., true, mid);
                    text(114., 73., &summary.title(), 14., true, white);
                    let pages = daily.len().div_ceil(14).max(1);
                    self.stats_page = self.stats_page.min(pages - 1);
                    if btn(
                        ui,
                        703.,
                        47.,
                        92.,
                        "更早日期",
                        0,
                        self.stats_page + 1 < pages,
                    ) {
                        self.stats_page += 1;
                    }
                    if btn(ui, 807., 47., 92., "更新日期", 0, self.stats_page > 0) {
                        self.stats_page -= 1;
                    }
                    if daily.is_empty() {
                        let message = if summary.refreshing > 0 {
                            "正在读取每日 Token 数据…"
                        } else if summary.failed > 0 {
                            "每日数据暂不可用，可点击左侧刷新重试"
                        } else if summary.daily_accounts > 0 {
                            "服务端暂无每日 Token 记录"
                        } else {
                            "服务端未返回每日 Token 数据"
                        };
                        center(553., 265., message, 14., true, mid);
                    } else {
                        let shown = &daily[stats::chart_range(daily.len(), self.stats_page)];
                        let peak = shown.iter().map(|(_, tokens)| *tokens).max().unwrap_or(0);
                        let left = 220.;
                        let top = 125.;
                        let width = 665.;
                        let height = 245.;
                        fill(left, top, width, height, 10, 0x17181e);
                        let bottom = top + height - 29.;
                        let chart_h = height - 60.;
                        p.line_segment(
                            [pos2(left + 34., top + 30.), pos2(left + 34., bottom)],
                            Stroke::new(1_f32, col(0x4a4b56)),
                        );
                        p.line_segment(
                            [pos2(left + 34., bottom), pos2(left + width - 18., bottom)],
                            Stroke::new(1_f32, col(0x4a4b56)),
                        );
                        let step = (width - 65.) / shown.len().max(1) as f32;
                        for (i, (date, tokens)) in shown.iter().enumerate() {
                            let bar_h = chart_h * (*tokens as f64 / peak.max(1) as f64) as f32;
                            let x = left + 40. + i as f32 * step + step * 0.18;
                            let bar_w = step * 0.64;
                            if *tokens > 0 {
                                p.rect_filled(
                                    rect(x, bottom - bar_h.max(1.), bar_w, bar_h.max(1.)),
                                    3,
                                    col(0x7d81c8),
                                );
                            }
                            if shown.len() <= 8 || i % 2 == 0 || i + 1 == shown.len() {
                                text(
                                    x,
                                    bottom + 17.,
                                    date.get(5..).unwrap_or(date),
                                    9.,
                                    false,
                                    dim,
                                );
                            }
                            if shown.len() <= 7 {
                                text(
                                    x,
                                    bottom - bar_h - 10.,
                                    &format_tokens(*tokens),
                                    9.,
                                    false,
                                    mid,
                                );
                            }
                            ui.interact(
                                rect(x, top + 27., bar_w.max(8.), height - 30.).translate(offset),
                                Id::new(("token-day", date)),
                                Sense::hover(),
                            )
                            .on_hover_text(
                                RichText::new(format!(
                                    "{date}\n{tokens} Token\n汇总已返回每日记录的账号"
                                ))
                                .font(font(12., false)),
                            );
                        }
                        text(
                            left + 42.,
                            top + 15.,
                            &format!("本页峰值 {}", format_tokens(peak)),
                            10.,
                            false,
                            mid,
                        );
                        text(
                            220.,
                            390.,
                            &format!(
                                "{} — {}  ·  第 {}/{} 页  ·  每页最多 14 个有记录日期",
                                shown[0].0,
                                shown[shown.len() - 1].0,
                                self.stats_page + 1,
                                pages
                            ),
                            10.5,
                            false,
                            dim,
                        );
                    }
                    text(
                        220.,
                        418.,
                        &format!(
                            "每日数据：{}/{} 个账号  ·  查询失败 {} 个{}",
                            summary.daily_accounts,
                            summary.accounts,
                            summary.failed,
                            if summary.stale > 0 {
                                " · 含上次值"
                            } else {
                                ""
                            }
                        ),
                        11.,
                        false,
                        mid,
                    );
                    ui.interact(
                        rect(215., 404., 680., 30.).translate(offset),
                        Id::new("token-summary"),
                        Sense::hover(),
                    )
                    .on_hover_text(RichText::new(summary.tooltip()).font(font(12., false)));
                    text(
                        220.,
                        450.,
                        "账号累计 Token（悬停查看完整数值）",
                        12.,
                        true,
                        mid,
                    );
                    let account_pages = book.len().div_ceil(5).max(1);
                    self.stats_accounts_page = self.stats_accounts_page.min(account_pages - 1);
                    if btn(
                        ui,
                        703.,
                        450.,
                        92.,
                        "上一页",
                        0,
                        self.stats_accounts_page > 0,
                    ) {
                        self.stats_accounts_page -= 1;
                    }
                    if btn(
                        ui,
                        807.,
                        450.,
                        92.,
                        "下一页",
                        0,
                        self.stats_accounts_page + 1 < account_pages,
                    ) {
                        self.stats_accounts_page += 1;
                    }
                    for (i, (id, label, _)) in book
                        .iter()
                        .skip(self.stats_accounts_page * 5)
                        .take(5)
                        .enumerate()
                    {
                        let y = 480. + i as f32 * 26.;
                        let entry = self.usages.get(id);
                        let amount = entry
                            .map(|e| e.amount_label())
                            .unwrap_or_else(|| "待查询".into());
                        let email = self.emails.get(id).map(String::as_str).unwrap_or(label);
                        p.with_clip_rect(rect(225., y - 12., 430., 24.)).text(
                            pos2(225., y),
                            Align2::LEFT_CENTER,
                            email,
                            font(11.5, false),
                            col(mid),
                        );
                        p.text(
                            pos2(885., y),
                            Align2::RIGHT_CENTER,
                            amount,
                            font(11.5, false),
                            col(white),
                        );
                        ui.interact(
                            rect(220., y - 12., 675., 24.).translate(offset),
                            Id::new(("account-tokens", id)),
                            Sense::hover(),
                        )
                        .on_hover_text(
                            RichText::new(format!(
                                "{email}\n{}",
                                entry
                                    .map(|e| e.tooltip())
                                    .unwrap_or_else(|| "等待查询".into())
                            ))
                            .font(font(12., false)),
                        );
                    }
                }

                // Transient operation messages use this same bottom region.
                let footer_available = self.enroll_rx.is_none()
                    && self.enroll_error.is_none()
                    && self.transfer_status.is_none()
                    && self.book.is_ok()
                    && self
                        .notice
                        .as_ref()
                        .is_none_or(|(start, _)| start.elapsed() >= Duration::from_millis(3600));
                if footer_available {
                    let (open_source, source_hover, source_down) = hit(
                        ui,
                        rect(114., 624., 878., 30.),
                        true,
                        "打开 GitHub 开源项目",
                    );
                    fill(
                        114.,
                        624.,
                        878.,
                        30.,
                        7,
                        if source_down {
                            0x454652
                        } else if source_hover {
                            0x292a35
                        } else {
                            0x1a1b21
                        },
                    );
                    center(
                        553.,
                        639.,
                        "开源项目  ·  github.com/SunXAbc/codex-accounts",
                        11.,
                        false,
                        if source_hover { 0xd8d8e4 } else { dim },
                    );
                    if open_source {
                        ctx.open_url(OpenUrl {
                            url: "https://github.com/SunXAbc/codex-accounts".into(),
                            new_tab: true,
                        });
                    }
                }
                if self.book.is_err() {
                    text(114., 616., "列表读取失败，已暂停保存", 13., true, 0xffaaaa);
                }
                if self.tab == 1 {
                    text(
                        130.,
                        551.,
                        if ready {
                            "登录状态使用 Windows 用户加密保存在本机。"
                        } else {
                            "已保存状态可直接切换；失效后需重新登录并保存。"
                        },
                        12.,
                        false,
                        dim,
                    );
                }
                if self.tab != tab {
                    self.tab = tab;
                    self.confirm = None;
                    ctx.request_repaint()
                }
                if prefs != self.prefs {
                    if [0,3,4].iter().any(|&i| self.prefs[i] && !prefs[i]) {
                        self.quota_cancel.take();
                        self.quota_pending=true;
                    }
                    self.prefs = prefs;
                    if fs::create_dir_all(dir())
                        .and_then(|_| {
                            fs::write(
                                dir().join("display.json"),
                                serde_json::to_vec(&prefs).unwrap(),
                            )
                        })
                        .is_err()
                    {
                        self.log("设置仅本次有效")
                    }
                    ctx.request_repaint()
                }
                if prefs[0] {
                    ctx.request_repaint_after(Duration::from_secs(1));
                    if self.last.elapsed().as_secs() >= 60 && !checking {
                        refresh = true;
                    }
                }
                if let Some(i) = remove {
                    let mut a = book;
                    let id = a[i].0.clone();
                    match vault::remove(&id) {
                        Ok(()) => {
                            a.remove(i);
                            self.commit(a, "已删除账号及加密登录快照。");
                            if self.book.as_ref().is_ok_and(|rows| !rows.iter().any(|r| r.0==id)) && self.notes.remove(&id).is_err(){self.notify("账号已删除，备注清理失败");}
                        }
                        Err(e) => self.notify(&e),
                    }
                }
                if add && busy {
                    self.notify("已有操作进行中，请完成或取消后再添加。");
                }
                if add && self.book.is_err() {
                    self.notify("账号列表读取失败，未保存。");
                }
                if let Some(id) = export_request {
                    self.start_transfer(Some(id));
                } else if add && !busy && self.book.is_ok() {
                    self.add_choice = true;
                    self.add_choice_opened = Instant::now();
                    ctx.request_repaint();
                } else if let Some((key, _)) = login_request {
                    self.start_enroll(Some(key));
                    ctx.request_repaint();
                } else if save || refresh || switch.is_some() {
                    self.confirm = None;
                    self.manual_refresh = manual;
                    self.saving = save;
                    if save && self.prefs[1] {
                        self.notice = Some((Instant::now(), "正在读取并保存当前账号…".into()));
                    }
                    self.refresh(switch, self.prefs[3] && (manual || (self.prefs[4] && !save)))
                }

                ctx.transform_layer_shapes(
                    ui.layer_id(),
                    emath::TSTransform::from_translation(offset),
                );
                let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                p.rect_filled(rect(0., 0., width, 27.), 0, Color32::BLACK);
                let icon = ctx.data_mut(|d| d.get_temp::<TextureHandle>(Id::new("icon")));
                if let Some(icon) = icon {
                    p.image(
                        icon.id(),
                        rect(7., 5., 17., 17.),
                        rect(0., 0., 1., 1.),
                        Color32::WHITE,
                    );
                }
                let summary =
                    stats::summary(self.book.as_ref().unwrap_or(&Vec::new()), &self.usages);
                text(30., 13.5, "Codex 账号管理", 12., false, white);
                text(152., 13.5, &summary.title(), 10.5, false, 0xb8b8c4);
                ctx.send_viewport_cmd(ViewportCommand::Title(format!(
                    "Codex 账号管理 · {}",
                    summary.title()
                )));
                p.text(pos2(width-154.,13.5),Align2::RIGHT_CENTER,self.speed.label(),font(10.5,false),col(mid));
                let drag = ui.interact(
                    rect(0., 0., width - 132., 27.),
                    Id::new("drag"),
                    Sense::click_and_drag(),
                );
                if drag.hovered() && ctx.pointer_hover_pos().is_some_and(|pt|pt.x>width-415.) {
                    drag.clone().on_hover_text(RichText::new("本机最近完成的一轮对话，输出 Token 增量除以整轮耗时，包含工具调用和等待时间。与账号列表无关。").font(font(12.,false)));
                }
                if drag.double_clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized))
                } else if drag.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag)
                }
                for k in 0..3 {
                    let r = rect(width - 132. + 44. * k as f32, 0., 44., 27.);
                    let a = ui.interact(r, Id::new(("title", k)), Sense::click());
                    if a.hovered() {
                        p.rect_filled(r, 0, col(if k == 2 { 0xc42b39 } else { 0x292a30 }));
                    }
                    let c = r.center();
                    let pen = Stroke::new(1.0_f32, Color32::WHITE);
                    if k == 0 {
                        p.line_segment([c - vec2(4.5, 0.), c + vec2(4.5, 0.)], pen);
                    } else if k == 1 {
                        if maximized {
                            p.rect_stroke(
                                Rect::from_center_size(c + vec2(1., -1.), vec2(8., 8.)),
                                0,
                                pen,
                                StrokeKind::Inside,
                            );
                        }
                        p.rect(
                            Rect::from_center_size(c, vec2(9., 9.)),
                            0,
                            Color32::TRANSPARENT,
                            pen,
                            StrokeKind::Inside,
                        );
                    } else {
                        for sign in [-1., 1.] {
                            let v = vec2(4., 4. * sign);
                            p.line_segment([c - v, c + v], pen);
                        }
                    }
                    if a.clicked() {
                        ctx.send_viewport_cmd(match k {
                            0 => ViewportCommand::Minimized(true),
                            1 => ViewportCommand::Maximized(!maximized),
                            _ => ViewportCommand::Close,
                        })
                    }
                }
            });

        self.add_account_dialog(ctx);
        self.notes.dialog(ctx);
        if env::args().any(|a| a == "--preview") {
            ctx.request_repaint_after(Duration::from_millis(80));
            if self.rx.is_none()
                && self.enroll_rx.is_none()
                && self.quota_rx.is_none()
                && !self.shot
            {
                self.shot = true;
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()))
            }
            let mut close = false;
            ctx.input(|i| {
                for e in &i.events {
                    if let Event::Screenshot { image, .. } = e {
                        let mut b =
                            format!("P6\n{} {}\n255\n", image.width(), image.height()).into_bytes();
                        for c in &image.pixels {
                            b.extend([c.r(), c.g(), c.b()])
                        }
                        let _ = fs::write("preview.ppm", b);
                        close = true;
                    }
                }
            });
            if close {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }
}

fn update_corners(frame: &eframe::Frame) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "user32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn SetWindowRgn(hwnd: isize, region: isize, repaint: i32) -> i32;
    }
    #[link(name = "dwmapi", kind = "raw-dylib")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attribute: u32, data: *const u32, size: u32) -> i32;
    }
    thread_local! {static LAST:std::cell::Cell<isize>=const{std::cell::Cell::new(0)};}
    let Ok(handle) = frame.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win) = handle.as_raw() else {
        return;
    };
    let hwnd = win.hwnd.get();
    if LAST.get() != hwnd {
        unsafe {
            // Keep a rectangular outer window on both Windows 10 and 11.
            // No manually clipped region: that creates jagged edges at scale.
            let _ = DwmSetWindowAttribute(hwnd, 33, &1, 4);
            SetWindowRgn(hwnd, 0, 1);
        }
        LAST.set(hwnd);
    }
}
fn dark_caption(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "dwmapi", kind = "raw-dylib")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, data: *const u32, size: u32) -> i32;
    }
    if let Ok(handle) = cc.window_handle() {
        if let RawWindowHandle::Win32(win) = handle.as_raw() {
            let set =
                |attr: u32, v: u32| unsafe { DwmSetWindowAttribute(win.hwnd.get(), attr, &v, 4) };
            if set(20, 1) < 0 {
                set(19, 1);
            }
            set(35, 0);
            set(36, 0xffffff);
            set(34, 0x191919);
        }
    }
}
fn main() -> eframe::Result {
    if env::args().any(|a| a == "--usage-check") {
        let report = quota::check();
        if let Ok(exe) = env::current_exe() {
            let _ = fs::write(
                exe.with_file_name("usage-check.json"),
                serde_json::to_vec_pretty(&report).unwrap(),
            );
        }
        std::process::exit(if report["currentAuthUnchanged"] == true {
            0
        } else {
            1
        });
    }
    if env::args().any(|a| a == "--transfer-self-test") {
        let report = transfer::self_test();
        if let Ok(exe) = env::current_exe() {
            let _ = fs::write(
                exe.with_file_name("transfer-self-test.json"),
                serde_json::to_vec_pretty(&report).unwrap(),
            );
        }
        std::process::exit(
            if report["ok"] == true && report["activeAuthUnchanged"] == true {
                0
            } else {
                1
            },
        );
    }
    if env::args().any(|a| a == "--enroll-smoke") {
        let report = enroll::smoke();
        if let Ok(exe) = env::current_exe() {
            let _ = fs::write(
                exe.with_file_name("enrollment-smoke.json"),
                serde_json::to_vec_pretty(&report).unwrap(),
            );
        }
        std::process::exit(
            if report["loginFlowStarted"] == true
                && report["cancelled"] == true
                && report["currentAuthUnchanged"] == true
            {
                0
            } else {
                1
            },
        );
    }
    if env::args().any(|a| a == "--compat-check") {
        let cli = codex_path();
        let version = cli
            .as_ref()
            .ok()
            .and_then(|path| {
                Command::new(path)
                    .arg("--version")
                    .creation_flags(0x08000000)
                    .output()
                    .ok()
            })
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let report = json!({"version":env!("CARGO_PKG_VERSION"),"target":"windows-x86_64","cliDetected":cli.is_ok(),"cliExecutable":version.is_some(),"cliVersion":version,"cliError":cli.err(),"externalLanguageRuntimeRequired":false,"bundledChineseFont":true,"codexHomeExists":vault::home().is_ok_and(|p|p.is_dir()),"accountSnapshotsPortableAcrossMachines":false});
        if let Ok(exe) = env::current_exe() {
            let _ = fs::write(
                exe.with_file_name("compatibility-check.json"),
                serde_json::to_vec_pretty(&report).unwrap(),
            );
        }
        std::process::exit(0);
    }
    if let Some(label) = env::args().find_map(|a| a.strip_prefix("--switch-to=").map(str::to_owned))
    {
        let result = (|| -> R<Value> {
            let book = load_book()?;
            let rows: Vec<_> = book.iter().filter(|(_, name, _)| *name == label).collect();
            if rows.len() != 1 {
                return Err("目标账号名称不存在或不唯一".into());
            }
            let state = vault::switch(&rows[0].0)?;
            Ok(
                json!({"ok":true,"cliLabel":state.label,"desktopRestartRequested":true,"desktopUiVerified":false}),
            )
        })();
        let report = match &result {
            Ok(v) => v.clone(),
            Err(e) => json!({"ok":false,"error":e}),
        };
        if let Ok(exe) = env::current_exe() {
            let _ = fs::write(
                exe.with_file_name("switch-result.json"),
                serde_json::to_vec_pretty(&report).unwrap(),
            );
        }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    if env::args().any(|a| a == "--diagnose") {
        let result = vault::diagnose();
        let report = match &result {
            Ok(v) => v.clone(),
            Err(e) => json!({"ok":false,"error":e}),
        };
        if let Ok(exe) = env::current_exe() {
            let _ = fs::write(
                exe.with_file_name("diagnostics-v018.json"),
                serde_json::to_vec_pretty(&report).unwrap(),
            );
        }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    if env::args().any(|a| a == "--save-current") {
        let result = vault::save_current();
        let report = match &result {
            Ok(v) => v.clone(),
            Err(e) => json!({"ok":false,"error":e}),
        };
        if let Ok(exe) = env::current_exe() {
            let _ = fs::write(
                exe.with_file_name("save-current-result.json"),
                serde_json::to_vec_pretty(&report).unwrap(),
            );
        }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    eframe::run_native(
        "Codex 账号管理",
        eframe::NativeOptions {
            viewport: ViewportBuilder::default()
                .with_icon(IconData {
                    rgba: include_bytes!(concat!(env!("OUT_DIR"), "/users.rgba")).to_vec(),
                    width: 64,
                    height: 64,
                })
                .with_decorations(false)
                .with_inner_size([1040., 735.])
                .with_resizable(false),
            ..Default::default()
        },
        Box::new(|cc| {
            dark_caption(cc);
            let icon = cc.egui_ctx.load_texture(
                "users",
                ColorImage::from_rgba_unmultiplied(
                    [64, 64],
                    include_bytes!(concat!(env!("OUT_DIR"), "/users.rgba")),
                ),
                TextureOptions::LINEAR,
            );
            cc.egui_ctx
                .data_mut(|d| d.insert_temp(Id::new("icon"), icon));
            Ok(Box::new(Desk::new(cc)))
        }),
    )
}
