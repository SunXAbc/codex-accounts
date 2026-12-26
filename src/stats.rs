use super::*;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Default, Debug)]
pub struct Summary {
    pub tokens: u64,
    pub known: usize,
    pub accounts: usize,
    pub daily_accounts: usize,
    pub refreshing: usize,
    pub failed: usize,
    pub stale: usize,
}
impl Summary {
    pub fn title(&self) -> String {
        let mut title = if self.accounts == 0 {
            "Token 总计：0".into()
        } else if self.known == 0 {
            if self.refreshing > 0 {
                "Token 总计：读取中…".into()
            } else {
                format!("Token 总计：未返回（0/{}）", self.accounts)
            }
        } else if self.known < self.accounts {
            format!(
                "Token 已知合计：{}（{}/{}）",
                format_tokens(self.tokens),
                self.known,
                self.accounts
            )
        } else {
            format!("Token 总计：{}", format_tokens(self.tokens))
        };
        if self.stale > 0 {
            title.push_str(" · 含上次值");
        } else if self.refreshing > 0 && self.known > 0 {
            title.push_str(" · 更新中");
        }
        title
    }
    pub fn tooltip(&self) -> String {
        format!(
            "已知累计：{} Token\n累计可用：{}/{} 个账号\n每日记录可用：{} 个账号\n正在更新：{} 个\n查询失败：{} 个（其中 {} 个保留上次数据）\n累计值及日期均以服务端返回为准，可能延迟更新。",
            self.tokens,
            self.known,
            self.accounts,
            self.daily_accounts,
            self.refreshing,
            self.failed,
            self.stale
        )
    }
}
pub fn summary(book: &Book, entries: &HashMap<String, quota::UsageEntry>) -> Summary {
    let mut result = Summary::default();
    let mut seen = HashSet::new();
    for (id, _, _) in book {
        if !seen.insert(id) {
            continue;
        }
        result.accounts += 1;
        if let Some(entry) = entries.get(id) {
            result.refreshing += usize::from(entry.refreshing);
            result.failed += usize::from(entry.error.is_some());
            if let Some(usage) = &entry.usage {
                result.stale += usize::from(entry.error.is_some());
                result.daily_accounts += usize::from(usage.daily.is_some());
                if let Some(value) = usage.lifetime {
                    result.tokens = result.tokens.saturating_add(value);
                    result.known += 1;
                }
            }
        }
    }
    result
}
pub fn daily(book: &Book, entries: &HashMap<String, quota::UsageEntry>) -> Vec<(String, u64)> {
    let mut totals = BTreeMap::<String, u64>::new();
    let mut seen = HashSet::new();
    for (id, _, _) in book {
        if !seen.insert(id) {
            continue;
        }
        if let Some(usage) = entries.get(id).and_then(|entry| entry.usage.as_ref()) {
            for (date, tokens) in usage.daily.iter().flatten() {
                let value = totals.entry(date.clone()).or_default();
                *value = value.saturating_add(*tokens);
            }
        }
    }
    totals.into_iter().collect()
}
pub fn chart_range(len: usize, page: usize) -> std::ops::Range<usize> {
    let end = len.saturating_sub(page.saturating_mul(14));
    end.saturating_sub(14)..end
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zero_unknown_failed_and_stale_are_distinct_and_duplicates_are_not_added() {
        let book = vec![
            ("a".into(), "a".into(), 0),
            ("b".into(), "b".into(), 0),
            ("a".into(), "a".into(), 0),
        ];
        let mut entries = HashMap::new();
        assert_eq!(summary(&book, &entries).accounts, 2);
        assert!(!summary(&book, &entries).title().contains("读取中"));
        entries.insert(
            "a".into(),
            quota::UsageEntry {
                usage: Some(quota::Usage {
                    lifetime: Some(0),
                    daily: Some(vec![]),
                    fetched: 1,
                }),
                error: Some("offline".into()),
                refreshing: false,
            },
        );
        let result = summary(&book, &entries);
        assert_eq!(
            (
                result.tokens,
                result.known,
                result.stale,
                result.daily_accounts
            ),
            (0, 1, 1, 1)
        );
        assert!(result.title().contains("含上次值"));
        assert_eq!(summary(&vec![], &entries).title(), "Token 总计：0");
    }
    #[test]
    fn calendar_buckets_merge_once_and_pages_keep_time_in_ascending_order() {
        let book = vec![("a".into(), "a".into(), 0), ("b".into(), "b".into(), 0)];
        let mut entries = HashMap::new();
        for (id, n) in [("a", 2), ("b", 5)] {
            entries.insert(
                id.into(),
                quota::UsageEntry {
                    usage: Some(quota::Usage {
                        lifetime: Some(n),
                        daily: Some(vec![("2026-12-25".into(), n), ("2026-12-24".into(), 0)]),
                        fetched: 1,
                    }),
                    error: None,
                    refreshing: false,
                },
            );
        }
        assert_eq!(
            daily(&book, &entries),
            vec![("2026-12-24".into(), 0), ("2026-12-25".into(), 7)]
        );
        assert_eq!(chart_range(30, 0), 16..30);
        assert_eq!(chart_range(30, 1), 2..16);
        assert_eq!(chart_range(30, 2), 0..2);
    }
}
