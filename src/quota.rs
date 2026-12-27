use super::*;
mod kickoff;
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
    pub kickoff: Option<String>,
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
    pub daily: Option<Vec<(String, u64)>>,
    pub fetched: u64,
}
#[derive(Clone, Debug)]
pub struct UsageEntry {
    pub usage: Option<Usage>,
    pub error: Option<String>,
    pub refreshing: bool,
}
pub enum Event {
    Result(String, R<Snapshot>),
    Usage(String, R<Usage>),
    Done,
}
pub fn spawn(
    ids: Vec<String>,
    send: bool,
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
            let (limits, usage) = read_account(&id, &stop, send);
            if tx.send(Event::Result(id.clone(), limits)).is_err()
                || tx.send(Event::Usage(id, usage)).is_err()
            {
                break;
            }
        }
        let _ = tx.send(Event::Done);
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
        kickoff: None,
    })
}
fn parse_usage(value: &Value) -> R<Usage> {
    let summary = &value["summary"];
    if !summary.is_object() {
        return Err("服务端未返回 Token 用量数据".into());
    }
    let daily = if value["dailyUsageBuckets"].is_null() {
        None
    } else {
        let mut dates = std::collections::BTreeMap::new();
        for bucket in value["dailyUsageBuckets"]
            .as_array()
            .ok_or("每日 Token 数据格式异常")?
        {
            let date = bucket["startDate"]
                .as_str()
                .filter(|d| valid_date(d))
                .ok_or("每日 Token 日期异常")?;
            let tokens = bucket["tokens"].as_u64().ok_or("每日 Token 数量异常")?;
            if dates.insert(date.to_owned(), tokens).is_some() {
                return Err("每日 Token 日期重复，未累加重复记录".into());
            }
        }
        Some(dates.into_iter().collect::<Vec<_>>())
    };
    let lifetime = summary["lifetimeTokens"].as_u64();
    if lifetime.is_none() && daily.is_none() {
        return Err("服务端未返回可用 Token 数量".into());
    }
    Ok(Usage {
        lifetime,
        daily,
        fetched: now(),
    })
}
fn valid_date(date: &str) -> bool {
    let b = date.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || b.iter()
            .enumerate()
            .any(|(i, c)| i != 4 && i != 7 && !c.is_ascii_digit())
    {
        return false;
    }
    let year: u32 = date[..4].parse().unwrap_or(0);
    let month: usize = date[5..7].parse().unwrap_or(0);
    let day: u32 = date[8..].parse().unwrap_or(0);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    year > 0 && (1..=12).contains(&month) && day > 0 && day <= days[month - 1]
}
impl UsageEntry {
    pub fn amount_label(&self) -> String {
        let status = if self.error.is_some() {
            " · 上次值"
        } else if self.refreshing {
            " · 更新中"
        } else {
            ""
        };
        if let Some(value) = self.usage.as_ref().and_then(|u| u.lifetime) {
            format!("{}{}", format_tokens(value), status)
        } else if self.refreshing {
            "读取中…".into()
        } else if self.error.is_some() {
            "不可用".into()
        } else {
            "未返回".into()
        }
    }
    pub fn tooltip(&self) -> String {
        let mut lines = vec!["账号累计 Token（服务端统计，可能延迟更新）".to_owned()];
        if let Some(usage) = &self.usage {
            if let Some(tokens) = usage.lifetime {
                lines.push(format!("累计：{tokens} Token"));
            }
            lines.push(format!("{}读取", age(usage.fetched)));
            if usage.daily.is_none() {
                lines.push("服务端未返回每日记录".into());
            }
        }
        if let Some(error) = &self.error {
            lines.push(format!("刷新失败：{error}"));
        } else if self.refreshing {
            lines.push("正在更新".into());
        }
        lines.join("\n")
    }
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
        if let Some(msg) = &self.kickoff {
            lines.push(msg.clone());
        }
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
                        } else if error["code"] == -32601 || text.contains("unknown variant") {
                            "当前 Codex 版本不支持此项用量查询"
                        } else {
                            "暂时无法读取用量，请稍后刷新"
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
// Use one verified client per account so the rate-limit and token reads cannot
// race to refresh the same saved credentials.
fn read_account(id: &str, stop: &mpsc::Receiver<()>, send: bool) -> (R<Snapshot>, R<Usage>) {
    let run = || -> R<(R<Snapshot>, R<Usage>)> {
        let (auth, original) = vault::usage_material(id)?;
        let home = Home::new(&auth)?;
        let mut client = Client::new(&home.path)?;
        let result = (|| {
            client.rpc(1, "initialize", json!({"clientInfo":{"name":"sessiondesk-usage","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}), stop)?;
            client.rpc(0, "initialized", json!({}), stop)?;
            let account = client.rpc(2, "account/read", json!({"refreshToken":false}), stop)?;
            if parse_account_read(&account)?.id != id {
                return Err("查询账号身份不符，未显示用量".into());
            }
            let mut limits = client
                .rpc(
                    3,
                    "account/rateLimits/read",
                    json!({"excludeResetCreditDetails":true}),
                    stop,
                )
                .and_then(|v| parse(&v));
            if let Ok(snapshot) = &mut limits {
                kickoff::check(id, snapshot, &mut client, stop, send);
            }
            let usage = if cancelled(stop) {
                Err("Token 查询已取消".into())
            } else {
                client
                    .rpc(4, "account/usage/read", json!({}), stop)
                    .and_then(|v| parse_usage(&v))
            };
            Ok((limits, usage))
        })();
        // Persist refreshed credentials even if one of the read endpoints fails.
        if let Ok(updated) = fs::read(home.path.join("auth.json")) {
            if updated.as_slice() != auth.as_slice() {
                let _ = vault::update_usage_auth(id, &original, &updated);
            }
        }
        result
    };
    match run() {
        Ok(result) => result,
        Err(error) => (Err(error.clone()), Err(error)),
    }
}
pub fn check() -> Value {
    let before = vault::home()
        .ok()
        .and_then(|p| fs::read(p.join("auth.json")).ok());
    let book = load_book().unwrap_or_default();
    let mut results = vec![];
    let (_tx, stop) = mpsc::channel();
    for (id, label, _) in book {
        let (limits, usage) = read_account(&id, &stop, false);
        let limits = match limits {
            Ok(snapshot) => json!({"ok":true,"usage":snapshot.value()}),
            Err(error) => json!({"ok":false,"error":error}),
        };
        let usage = match usage {
            Ok(usage) => {
                json!({"ok":true,"lifetimeTokens":usage.lifetime,"dailyUsageBuckets":usage.daily,"fetched":usage.fetched})
            }
            Err(error) => json!({"ok":false,"error":error}),
        };
        results.push(json!({"label":label,"limits":limits,"tokens":usage}));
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
        assert_eq!(usage.daily, Some(vec![("2026-12-25".into(), 42)]));
    }
    #[test]
    fn malformed_dates_and_duplicate_days_do_not_reach_the_chart() {
        for date in [
            "",
            "x",
            "短日期",
            "2026-13-01",
            "2026-02-29",
            "0000-01-01",
            "2026-12-25junk",
        ] {
            assert!(parse_usage(&json!({"summary":{"lifetimeTokens":10},"dailyUsageBuckets":[{"startDate":date,"tokens":1}]})).is_err(), "{date}");
        }
        assert!(valid_date("2024-02-29"));
        assert!(!valid_date("1900-02-29"));
        assert!(valid_date("2000-02-29"));
        assert!(parse_usage(&json!({"summary":{"lifetimeTokens":10},"dailyUsageBuckets":[{"startDate":"2026-12-25","tokens":1},{"startDate":"2026-12-25","tokens":1}]})).is_err());
    }
    #[test]
    fn unknown_counts_are_not_zero_and_daily_order_is_normalized() {
        assert!(
            parse_usage(&json!({"summary":{"lifetimeTokens":null},"dailyUsageBuckets":null}))
                .is_err()
        );
        let usage =
            parse_usage(&json!({"summary":{"lifetimeTokens":0},"dailyUsageBuckets":null})).unwrap();
        assert_eq!(usage.lifetime, Some(0));
        assert!(usage.daily.is_none());
        let usage = parse_usage(&json!({"summary":{},"dailyUsageBuckets":[{"startDate":"2026-12-25","tokens":0},{"startDate":"2026-12-24","tokens":3}]})).unwrap();
        assert_eq!(usage.daily.unwrap()[0].0, "2026-12-24");
        assert!(
            parse_usage(
                &json!({"summary":{},"dailyUsageBuckets":[{"startDate":"2026-12-25","tokens":-1}]})
            )
            .is_err()
        );
    }
    #[test]
    fn token_errors_finish_loading_and_preserve_last_value_explicitly() {
        let mut entry = UsageEntry {
            usage: None,
            error: Some("offline".into()),
            refreshing: false,
        };
        assert_eq!(entry.amount_label(), "不可用");
        entry.usage = Some(Usage {
            lifetime: Some(42),
            daily: None,
            fetched: 1,
        });
        assert!(entry.amount_label().contains("上次值"));
        assert!(entry.tooltip().contains("offline"));
        assert!(entry.tooltip().contains("42 Token"));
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
