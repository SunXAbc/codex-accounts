use super::*;
const PERIOD: u64 = 5 * 3600;
fn eligible(s: &Snapshot) -> bool {
    s.allowed == Some(true)
        && s.primary.as_ref().is_some_and(|w| {
            w.minutes == Some(300)
                && w.remaining == 100
                && w.resets
                    .is_none_or(|r| r <= s.fetched || r.abs_diff(s.fetched + PERIOD) <= 5)
        })
        && s.secondary.as_ref().is_none_or(|w| w.remaining > 0)
}
fn available(path: &Path, id: &str, at: u64) -> R<Option<HashMap<String, u64>>> {
    let history: HashMap<String, u64> = match fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).map_err(|_| "记录损坏")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(_) => return Err("无法读取记录".into()),
    };
    if history
        .get(id)
        .is_some_and(|t| at.saturating_sub(*t) < PERIOD)
    {
        return Ok(None);
    }
    Ok(Some(history))
}
fn reserve(path: &Path, id: &str, at: u64) -> R<bool> {
    let Some(mut history) = available(path, id, at)? else {
        return Ok(false);
    };
    history.insert(id.to_owned(), at);
    vault::atomic(
        path,
        &serde_json::to_vec(&history).map_err(|_| "无法写入记录")?,
    )?;
    Ok(true)
}
fn send(client: &mut Client, id: &str, stop: &mpsc::Receiver<()>) -> R<&'static str> {
    let path = dir().join("kickoff.json");
    if available(&path, id, now())?.is_none() {
        return Ok("5 小时内已尝试");
    }
    let thread = client.rpc(
        5,
        "thread/start",
        json!({
        "ephemeral":true,"sandbox":"read-only","approvalPolicy":"never",
        "config":{"web_search":"disabled","features.shell_tool":false}
        }),
        stop,
    )?;
    let thread_id = thread["thread"]["id"].as_str().ok_or("会话未创建")?;
    {
        let _guard = vault::Lock::acquire()?;
        if cancelled(stop) || !vault::has(id) {
            return Ok("已取消");
        }
        if !reserve(&path, id, now())? {
            return Ok("5 小时内已尝试");
        }
    }
    if cancelled(stop) {
        return Ok("已取消");
    }
    let response=client.rpc(6,"turn/start",json!({"threadId":thread_id,"input":[{"type":"text","text":"Reply only OK. Do not use any tools.","text_elements":[]}]}),stop)?;
    let turn = response["turn"]["id"].as_str().ok_or("未确认发送")?;
    let deadline = Instant::now() + Duration::from_secs(45);
    while !cancelled(stop) && Instant::now() < deadline {
        match client.messages.recv_timeout(Duration::from_millis(150)) {
            Ok(Ok(v))
                if v["method"] == "turn/completed"
                    && v["params"]["threadId"] == thread_id
                    && v["params"]["turn"]["id"] == turn =>
            {
                return Ok(if v["params"]["turn"]["status"] == "completed" {
                    "已回复"
                } else {
                    "请求未完成"
                });
            }
            Ok(Ok(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    Ok("未确认回复")
}
pub(super) fn check(
    id: &str,
    s: &mut Snapshot,
    client: &mut Client,
    stop: &mpsc::Receiver<()>,
    enabled: bool,
) {
    if !enabled || cancelled(stop) {
        return;
    }
    if !eligible(s) {
        if s.primary.as_ref().is_some_and(|w| w.remaining == 100) {
            s.kickoff = Some("已跳过".into());
        }
        return;
    }
    let result = send(client, id, stop).unwrap_or("发送未确认");
    if result == "已回复" && !cancelled(stop) {
        let mut confirmed = false;
        if let Ok(next) = client
            .rpc(
                7,
                "account/rateLimits/read",
                json!({"excludeResetCreditDetails":true}),
                stop,
            )
            .and_then(|v| parse(&v))
        {
            confirmed = next.primary.as_ref().is_some_and(|w| {
                w.minutes == Some(300)
                    && w.remaining < 100
                    && w.resets.is_some_and(|t| t > next.fetched)
            });
            *s = next;
        }
        s.kickoff = Some(
            if confirmed {
                "已回复，额度已更新"
            } else {
                "已回复，计时待确认"
            }
            .into(),
        );
    } else {
        s.kickoff = Some(result.to_owned());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_full_idle_allowed_five_hour_windows() {
        let mut s=parse(&json!({"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":0,"windowDurationMins":300},"secondary":{"usedPercent":2}}})).unwrap();
        assert!(eligible(&s));
        s.primary.as_mut().unwrap().resets = Some(s.fetched + 300);
        assert!(!eligible(&s));
        s.primary.as_mut().unwrap().resets = Some(s.fetched + PERIOD + 1);
        assert!(eligible(&s));
        s.allowed = None;
        assert!(!eligible(&s));
        s.allowed = Some(true);
        s.secondary.as_mut().unwrap().remaining = 0;
        assert!(!eligible(&s));
        s.secondary = None;
        s.primary.as_mut().unwrap().remaining = 99;
        assert!(!eligible(&s));
    }
    #[test]
    fn persistent_cooldown_survives_restart_and_clock_rollback() {
        let path = env::temp_dir().join(format!("desk-window-{}.json", std::process::id()));
        assert!(reserve(&path, "one", 100).unwrap());
        assert!(!reserve(&path, "one", 10).unwrap());
        assert!(reserve(&path, "two", 101).unwrap());
        assert!(!reserve(&path, "one", 100 + PERIOD - 1).unwrap());
        assert!(reserve(&path, "one", 100 + PERIOD).unwrap());
        fs::write(&path, b"invalid").unwrap();
        assert!(reserve(&path, "three", 100).is_err());
        fs::remove_file(path).unwrap();
    }
}
