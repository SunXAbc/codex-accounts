use super::*;
use std::io::{Read, Seek, SeekFrom};
#[derive(Default)]
pub struct Monitor {
    last: Option<Instant>,
    rx: Option<mpsc::Receiver<Option<f64>>>,
    value: Option<f64>,
}
impl Monitor {
    pub fn poll(&mut self, ctx: &Context) {
        if self.last.is_none_or(|t| t.elapsed().as_secs() >= 30) && self.rx.is_none() {
            let (tx, rx) = mpsc::channel();
            self.rx = Some(rx);
            self.last = Some(Instant::now());
            let ctx = ctx.clone();
            thread::spawn(move || {
                let _ = tx.send(latest());
                ctx.request_repaint();
            });
        }
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(v) => {
                    self.value = v;
                    self.rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.rx = None,
                _ => {}
            }
        }
        ctx.request_repaint_after(Duration::from_secs(30));
    }
    pub fn label(&self) -> String {
        self.value
            .map(|v| format!("本机上轮均速  {v:.1} Token/s"))
            .unwrap_or_else(|| "本机上轮均速  —".into())
    }
}
fn latest() -> Option<f64> {
    let mut dirs = vec![vault::home().ok()?.join("sessions")];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .bytes()
                    .all(|c| c.is_ascii_digit())
            {
                dirs.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|e| e == "jsonl")
                && entry.file_name().to_string_lossy().starts_with("rollout-")
            {
                if let Ok(time) = entry.metadata().and_then(|m| m.modified()) {
                    files.push((time, path));
                }
            }
        }
    }
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .take(4)
        .filter_map(|(_, path)| {
            let mut f = fs::File::open(path).ok()?;
            let start = f.metadata().ok()?.len().saturating_sub(12 * 1024 * 1024);
            f.seek(SeekFrom::Start(start)).ok()?;
            let mut bytes = Vec::new();
            f.take(12 * 1024 * 1024).read_to_end(&mut bytes).ok()?;
            let events = bytes.split(|b| *b == b'\n').filter_map(|line| {
                if line.len() > 65536
                    || !line[..line.len().min(120)]
                        .windows(11)
                        .any(|s| s == br#""event_msg""#)
                {
                    return None;
                }
                let mut v: Value = serde_json::from_slice(line).ok()?;
                (v["type"] == "event_msg").then(|| v["payload"].take())
            });
            rate(events)
        })
        .max_by_key(|x| x.0)
        .map(|x| x.1)
}
fn rate(events: impl Iterator<Item = Value>) -> Option<(u64, f64)> {
    let mut total: Option<u64> = None;
    let mut turn = None;
    let mut last = None;
    for e in events {
        match e["type"].as_str() {
            Some("task_started") => turn = e["turn_id"].as_str().map(|id| (id.to_owned(), total)),
            Some("token_count") => {
                let Some(n) = e
                    .pointer("/info/total_token_usage/output_tokens")
                    .and_then(Value::as_u64)
                else {
                    continue;
                };
                if total.is_some_and(|t| t > n) {
                    turn = None;
                }
                total = Some(n);
            }
            Some("task_complete") => {
                if let Some((id, Some(base))) = turn.take() {
                    if e["turn_id"] == id {
                        let ms = e["duration_ms"].as_u64().unwrap_or_default();
                        if let (Some(n), Some(at)) = (total, e["completed_at"].as_u64()) {
                            if n > base && ms > 0 {
                                last = Some((at, (n - base) as f64 * 1000. / ms as f64));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    last
}
#[test]
fn speed_uses_matching_completed_turn_and_counter_delta() {
    let mut events = vec![
        json!({"type":"token_count","info":{"total_token_usage":{"output_tokens":30}}}),
        json!({"type":"task_started","turn_id":"a"}),
        json!({"type":"token_count","info":{"total_token_usage":{"output_tokens":80}}}),
    ];
    assert_eq!(rate(events.clone().into_iter()), None);
    events
        .push(json!({"type":"task_complete","turn_id":"a","duration_ms":2000,"completed_at":123}));
    assert_eq!(rate(events.clone().into_iter()), Some((123, 25.)));
    events[3]["turn_id"] = json!("b");
    assert_eq!(rate(events.into_iter()), None);
}
