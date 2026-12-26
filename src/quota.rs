use super::*;
use std::{
    collections::HashMap,
    path::Path,
    process::{Child, ChildStdin},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Debug)]
pub struct Window {
    pub remaining: i64,
    pub minutes: Option<i64>,
    pub resets: Option<u64>,
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub primary: Option<Window>,
    pub secondary: Option<Window>,
    pub credits: Option<String>,
    pub unlimited_credits: bool,
    pub allowed: Option<bool>,
    pub fetched: u64,
}
#[derive(Clone, Debug)]
pub struct Entry {
    pub snapshot: Option<Snapshot>,
    pub error: Option<String>,
    pub refreshing: bool,
}
#[derive(Clone, Debug)]
pub struct Usage {
    pub lifetime: Option<u64>,
    pub daily: Vec<(String, u64)>,
}
#[derive(Clone, Debug)]
pub struct UsageEntry {
    pub usage: Option<Usage>,
    pub error: Option<String>,
    pub refreshing: bool,
}
pub enum Event {
    Result(String, R<Snapshot>),
    Done,
}
pub enum UsageEvent {
    Result(String, R<Usage>),
    Done,
}
pub fn spawn(
    ids: Vec<String>,
) -> (
    mpsc::Receiver<Event>,
    mpsc::Sender<()>,
    thread::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::channel();
    let (cancel, stop) = mpsc::channel();
    let worker = thread::spawn(move || {
        for id in ids {
            if cancelled(&stop) {
                break;
            }
            let result = read(&id, &stop);
            if tx.send(Event::Result(id, result)).is_err() {
                break;
            }
        }
        let _ = tx.send(Event::Done);
    });
    (rx, cancel, worker)
}
pub fn spawn_usage(
    ids: Vec<String>,
) -> (
    mpsc::Receiver<UsageEvent>,
    mpsc::Sender<()>,
    thread::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::channel();
    let (cancel, stop) = mpsc::channel();
    let worker = thread::spawn(move || {
        for id in ids {
            if cancelled(&stop) {
                break;
            }
            let result = read_usage(&id, &stop);
            if tx.send(UsageEvent::Result(id, result)).is_err() {
                break;
            }
        }
        let _ = tx.send(UsageEvent::Done);
    });
    (rx, cancel, worker)
}
fn cancelled(stop: &mpsc::Receiver<()>) -> bool {
    !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty))
}
fn parse_window(value: &Value) -> Option<Window> {
    let used = value["usedPercent"].as_i64()?;
    if !(0..=100).contains(&used) {
        return None;
    }
    Some(Window {
        remaining: 100 - used,
        minutes: value["windowDurationMins"].as_i64().filter(|m| *m > 0),
        resets: value["resetsAt"].as_u64(),
    })
}
fn parse(value: &Value) -> R<Snapshot> {
    let bucket = value["rateLimitsByLimitId"]
        .get("codex")
        .filter(|v| v.is_object())
        .unwrap_or(&value["rateLimits"]);
    if !bucket.is_object() {
        return Err("服务端未返回额度数据".into());
    }
    let credits = &bucket["credits"];
    let balance = match &credits["balance"] {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    Ok(Snapshot {
        primary: parse_window(&bucket["primary"]),
        secondary: parse_window(&bucket["secondary"]),
        credits: balance,
        unlimited_credits: credits["unlimited"] == true,
        allowed: value["ordinaryUsageAllowed"].as_bool(),
        fetched: now(),
    })
}
fn parse_usage(value: &Value) -> R<Usage> {
    let summary = &value["summary"];
    if !summary.is_object() {
        return Err("服务端未返回 Token 用量数据".into());
    }
    let daily = value["dailyUsageBuckets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|bucket| {
            let date = bucket["startDate"].as_str()?.trim();
            if date.is_empty() {
                return None;
            }
            Some((date.to_owned(), bucket["tokens"].as_u64()?))
        })
        .collect::<Vec<_>>();
    let lifetime = summary["lifetimeTokens"].as_u64();
    if lifetime.is_none() && daily.is_empty() {
        return Err("服务端未返回可用 Token 数量".into());
    }
    Ok(Usage { lifetime, daily })
}
fn window_label(window: &Window, fallback: &str) -> String {
    match window.minutes {
        Some(300) => "5 小时".into(),
        Some(10080) => "每周".into(),
        Some(minutes) if minutes % 1440 == 0 => format!("{} 天", minutes / 1440),
        Some(minutes) if minutes % 60 == 0 => format!("{} 小时", minutes / 60),
        Some(minutes) => format!("{minutes} 分钟"),
        None => fallback.into(),
    }
}
impl Snapshot {
    pub fn summary(&self) -> String {
        let primary = self
            .primary
            .as_ref()
            .map(|w| format!("{} 剩余 {}%", window_label(w, "短期"), w.remaining))
            .unwrap_or("短期：未返回".into());
        let secondary = self
            .secondary
            .as_ref()
            .map(|w| format!("{} 剩余 {}%", window_label(w, "长期"), w.remaining))
            .unwrap_or("长期：未返回".into());
        format!("{primary}    ·    {secondary}")
    }
    pub fn credits_label(&self) -> String {
        if self.unlimited_credits {
            "积分：不限额".into()
        } else {
            format!("积分：{}", self.credits.as_deref().unwrap_or("未返回"))
        }
    }
    pub fn low(&self) -> bool {
        self.primary.as_ref().is_some_and(|w| w.remaining <= 15)
            || self.secondary.as_ref().is_some_and(|w| w.remaining <= 15)
            || self.allowed == Some(false)
    }
    pub fn tooltip(&self) -> String {
        let mut lines = vec![self.summary(), self.credits_label()];
        for (window, fallback) in [(&self.primary, "短期"), (&self.secondary, "长期")] {
            if let Some(window) = window {
                let reset = match window.resets {
                    Some(at) if at > now() => {
                        let mins = (at - now()).div_ceil(60);
                        if mins >= 1440 {
                            format!("约 {} 天 {} 小时后重置", mins / 1440, (mins % 1440) / 60)
                        } else if mins >= 60 {
                            format!("约 {} 小时 {} 分钟后重置", mins / 60, mins % 60)
                        } else {
                            format!("约 {mins} 分钟后重置")
                        }
                    }
                    Some(_) => "已到上次重置时间，请刷新确认".into(),
                    None => "未返回重置时间".into(),
                };
                lines.push(format!("{}：{}", window_label(window, fallback), reset));
            }
        }
        if self.allowed == Some(false) {
            lines.push("服务端暂不允许套餐内用量".into());
        }
        lines.push(format!("{}更新", age(self.fetched)));
        lines.join("\n")
    }
    pub fn value(&self) -> Value {
        let window = |value: &Option<Window>| {
            value.as_ref().map(|w|json!({"remainingPercent":w.remaining,"windowDurationMins":w.minutes,"resetsAt":w.resets}))
        };
        json!({"primary":window(&self.primary),"secondary":window(&self.secondary),"creditsBalance":self.credits,"creditsUnlimited":self.unlimited_credits,"ordinaryUsageAllowed":self.allowed,"fetchedAt":self.fetched})
    }
}
struct Home {
    path: PathBuf,
}
impl Home {
    fn new(auth: &[u8]) -> R<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = dir().join("usage-probes");
        fs::create_dir_all(&parent).map_err(|_| "无法创建独立额度查询目录")?;
        let home = Self {
            path: parent.join(format!(
                "{}-{}-{}",
                std::process::id(),
                now(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )),
        };
        fs::create_dir(&home.path).map_err(|_| "无法创建独立额度查询目录")?;
        fs::write(
            home.path.join("config.toml"),
            "cli_auth_credentials_store=\"file\"\n",
        )
        .and_then(|_| fs::write(home.path.join("auth.json"), auth))
        .map_err(|_| "无法准备额度查询")?;
        Ok(home)
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        if let (Ok(path), Ok(parent)) = (
            self.path.canonicalize(),
            dir().join("usage-probes").canonicalize(),
        ) {
            if path != parent && path.starts_with(&parent) {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
}
struct Client {
    child: Child,
    input: Option<ChildStdin>,
    messages: mpsc::Receiver<R<Value>>,
    reader: Option<thread::JoinHandle<()>>,
}
impl Client {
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
            .map_err(|_| "无法启动额度查询进程")?;
        let input = child.stdin.take().ok_or("额度查询输入不可用")?;
        let output = child.stdout.take().ok_or("额度查询输出不可用")?;
        let (tx, messages) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let value = line
                    .map_err(|_| "额度查询通信中断".to_owned())
                    .and_then(|l| {
                        serde_json::from_str(&l).map_err(|_| "额度查询响应异常".to_owned())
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
    fn rpc(&mut self, id: u8, method: &str, params: Value, stop: &mpsc::Receiver<()>) -> R<Value> {
        let mut message = json!({"method":method,"params":params});
        if id > 0 {
            message["id"] = json!(id);
        }
        let input = self.input.as_mut().ok_or("额度查询已结束")?;
        writeln!(input, "{message}")
            .and_then(|_| input.flush())
            .map_err(|_| "额度查询通信中断")?;
        if id == 0 {
            return Ok(Value::Null);
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if cancelled(stop) {
                return Err("额度查询已取消".into());
            }
            if Instant::now() > deadline {
                return Err("额度查询超时，请稍后刷新".into());
            }
            match self.messages.recv_timeout(Duration::from_millis(150)) {
                Ok(Ok(value)) if value["id"] == id => {
                    if let Some(error) = value.get("error") {
                        let text = error["message"].as_str().unwrap_or("").to_ascii_lowercase();
                        return Err(if text.contains("401")
                            || text.contains("unauthorized")
                            || text.contains("refresh token")
                            || text.contains("expired")
                        {
                            "登录状态失效，请预登录此账号"
                        } else if text.contains("429") {
                            "查询过于频繁，请稍后刷新"
                        } else if error["code"] == -32601 {
                            "当前 Codex 版本不支持额度查询"
                        } else {
                            "暂时无法读取额度，请稍后刷新"
                        }
                        .into());
                    }
                    return Ok(value["result"].clone());
                }
                Ok(Ok(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err("额度查询进程已退出".into()),
            }
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            use std::os::windows::io::AsRawHandle;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn CancelSynchronousIo(thread: *mut std::ffi::c_void) -> i32;
            }
            let deadline = Instant::now() + Duration::from_secs(1);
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
fn read(id: &str, stop: &mpsc::Receiver<()>) -> R<Snapshot> {
    let (auth, original) = vault::usage_material(id)?;
    let home = Home::new(&auth)?;
    let mut client = Client::new(&home.path)?;
    client.rpc(1,"initialize",json!({"clientInfo":{"name":"sessiondesk-usage","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}),stop)?;
    client.rpc(0, "initialized", json!({}), stop)?;
    let account = client.rpc(2, "account/read", json!({"refreshToken":false}), stop)?;
    if parse_account_read(&account)?.id != id {
        return Err("查询账号身份不符，未显示额度".into());
    }
    let result = client.rpc(
        3,
        "account/rateLimits/read",
        json!({"excludeResetCreditDetails":true}),
        stop,
    );
    // The official client can refresh its token during a read. Persist only
    // this account's new snapshot and only if the original hasn't changed.
    if let Ok(updated) = fs::read(home.path.join("auth.json")) {
        if updated.as_slice() != auth.as_slice() {
            let _ = vault::update_usage_auth(id, &original, &updated);
        }
    }
    parse(&result?)
}
fn read_usage(id: &str, stop: &mpsc::Receiver<()>) -> R<Usage> {
    let (auth, original) = vault::usage_material(id)?;
    let home = Home::new(&auth)?;
    let mut client = Client::new(&home.path)?;
    client.rpc(
        1,
        "initialize",
        json!({"clientInfo":{"name":"sessiondesk-usage","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}),
        stop,
    )?;
    let account = client.rpc(2, "account/read", json!({"refreshToken":false}), stop)?;
    if parse_account_read(&account)?.id != id {
        return Err("Token 查询账号身份不符".into());
    }
    let result = client.rpc(3, "account/usage/read", json!({}), stop);
    if let Ok(updated) = fs::read(home.path.join("auth.json")) {
        if updated.as_slice() != auth.as_slice() {
            let _ = vault::update_usage_auth(id, &original, &updated);
        }
    }
    parse_usage(&result?)
}
pub fn check() -> Value {
    let before = vault::home()
        .ok()
        .and_then(|p| fs::read(p.join("auth.json")).ok());
    let book = load_book().unwrap_or_default();
    let mut results = vec![];
    let (_tx, stop) = mpsc::channel();
    for (id, label, _) in book {
        let result = read(&id, &stop);
        results.push(match result {
            Ok(snapshot) => json!({"label":label,"ok":true,"usage":snapshot.value()}),
            Err(error) => json!({"label":label,"ok":false,"error":error}),
        });
    }
    let after = vault::home()
        .ok()
        .and_then(|p| fs::read(p.join("auth.json")).ok());
    json!({"accounts":results,"currentAuthUnchanged":before==after})
}
pub fn empty_entries() -> HashMap<String, Entry> {
    HashMap::new()
}
pub fn empty_usage_entries() -> HashMap<String, UsageEntry> {
    HashMap::new()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remaining_percent_is_not_used_percent() {
        let snapshot=parse(&json!({"rateLimits":{"primary":{"usedPercent":47,"windowDurationMins":300},"secondary":{"usedPercent":7,"windowDurationMins":10080},"credits":{"balance":"0"}}})).unwrap();
        assert_eq!(snapshot.primary.as_ref().unwrap().remaining, 53);
        assert!(snapshot.summary().contains("每周 剩余 93%"));
        assert_eq!(snapshot.credits_label(), "积分：0");
    }
    #[test]
    fn token_usage_keeps_real_daily_values() {
        let usage = parse_usage(&json!({
            "summary":{"lifetimeTokens":12345},
            "dailyUsageBuckets":[{"startDate":"2026-12-25","tokens":42}]
        }))
        .unwrap();
        assert_eq!(usage.lifetime, Some(12345));
        assert_eq!(usage.daily, vec![("2026-12-25".into(), 42)]);
    }
    #[test]
    fn missing_credits_and_window_are_not_zero() {
        let snapshot =
            parse(&json!({"rateLimits":{"primary":null,"credits":{"balance":null}}})).unwrap();
        assert!(snapshot.primary.is_none());
        assert_eq!(snapshot.credits_label(), "积分：未返回");
        assert!(!snapshot.summary().contains("剩余 0%"));
    }
    #[test]
    fn codex_bucket_and_valid_percent() {
        let snapshot=parse(&json!({"rateLimits":{"primary":{"usedPercent":99}},"rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":15},"credits":{"unlimited":true}}}})).unwrap();
        assert_eq!(snapshot.primary.as_ref().unwrap().remaining, 85);
        assert_eq!(snapshot.credits_label(), "积分：不限额");
        assert!(parse_window(&json!({"usedPercent":150})).is_none());
        assert!(parse(&json!({})).is_err());
    }
    #[test]
    fn past_reset_and_blocked_state_do_not_infer_recovery() {
        let snapshot=parse(&json!({"ordinaryUsageAllowed":false,"rateLimits":{"primary":{"usedPercent":70,"windowDurationMins":300,"resetsAt":1}}})).unwrap();
        assert_eq!(snapshot.primary.as_ref().unwrap().remaining, 30);
        assert!(snapshot.low());
        assert!(snapshot.tooltip().contains("请刷新确认"));
        assert_eq!(snapshot.allowed, Some(false));
    }
}
