//! The notifications Windows currently holds, grouped by app.

use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq)]
pub struct NotifItem {
    pub id: u32,
    pub aumid: String,
    pub app: String,
    pub title: String,
    pub body: String,
    pub at_ms: i64,
    pub avatar: Option<String>,
}

#[derive(Default)]
pub struct NotifStore {
    pub items: Vec<NotifItem>,
}

impl NotifStore {
    /// Adds or refreshes an item; true when Windows had not shown it before.
    pub fn upsert(&mut self, n: NotifItem) -> bool {
        match self.items.iter_mut().find(|i| i.id == n.id) {
            Some(i) => {
                *i = n;
                false
            }
            None => {
                self.items.push(n);
                true
            }
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.items.retain(|i| i.id != id);
    }

    /// Empties the list, returning the ids that were in it.
    pub fn clear(&mut self) -> Vec<u32> {
        self.items.drain(..).map(|i| i.id).collect()
    }

    /// Items per app, newest first; apps ordered by their newest item.
    pub fn grouped(&self) -> Vec<(String, Vec<&NotifItem>)> {
        let mut sorted: Vec<&NotifItem> = self.items.iter().collect();
        sorted.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then(b.id.cmp(&a.id)));
        let mut out: Vec<(String, Vec<&NotifItem>)> = Vec::new();
        for i in sorted {
            match out.iter_mut().find(|(app, _)| *app == i.app) {
                Some((_, v)) => v.push(i),
                None => out.push((i.app.clone(), vec![i])),
            }
        }
        out
    }

    /// Drops items Windows no longer has (dismissed elsewhere).
    pub fn sync(&mut self, current_ids: &HashSet<u32>) {
        self.items.retain(|i| current_ids.contains(&i.id));
    }
}

/// The muted list with `app` added (unless it is already there).
pub fn muted_with(muted: &[String], app: &str) -> Vec<String> {
    let mut out = muted.to_vec();
    if !is_muted(app, muted) {
        out.push(app.to_string());
    }
    out
}

/// Whether notifications from `app` are muted (exact name, any case).
pub fn is_muted(app: &str, muted: &[String]) -> bool {
    muted.iter().any(|m| m.eq_ignore_ascii_case(app))
}

fn exe_stem(exe: &str) -> &str {
    let file = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file)
}

/// Extracts the first `https://` or `http://` link from notification text.
pub fn extract_first_url(title: &str, body: &str) -> Option<String> {
    for src in [body, title] {
        for word in src.split_whitespace() {
            let trimmed = word.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';' | '.'));
            if (trimmed.starts_with("https://") || trimmed.starts_with("http://")) && trimmed.len() > 10 {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Picks the best matching taskbar window for a notification or agent alert,
/// preserving Z-order when multiple windows score equally.
pub fn pick_target_hwnd(windows: &[crate::taskbar::tasks::TaskWindow], aumid: &str, app: &str, hint: &str) -> Option<isize> {
    let aumid_lc = aumid.trim().to_ascii_lowercase();
    let app_lc = app.trim().to_ascii_lowercase();
    let hint_lc = hint.trim().to_ascii_lowercase();

    let mut best: Option<(u32, isize)> = None;
    for w in windows {
        let stem_lc = exe_stem(&w.exe).to_ascii_lowercase();
        let title_lc = w.title.to_ascii_lowercase();
        let w_aumid = w.aumid.as_deref().unwrap_or("").trim().to_ascii_lowercase();

        let app_score = if !aumid_lc.is_empty() && !w_aumid.is_empty() && w_aumid == aumid_lc {
            100
        } else if !aumid_lc.is_empty() && stem_lc.len() >= 3 && aumid_lc.contains(&stem_lc) {
            80
        } else if !app_lc.is_empty() && !stem_lc.is_empty() && stem_lc == app_lc {
            75
        } else if !app_lc.is_empty()
            && stem_lc.len() >= 3
            && app_lc.len() >= 3
            && (app_lc.contains(&stem_lc) || stem_lc.contains(&app_lc))
        {
            60
        } else if app_lc.len() >= 3 && title_lc.contains(&app_lc) {
            40
        } else {
            0
        };
        if app_score == 0 {
            continue;
        }
        let hint_score = if hint_lc.len() >= 2 && title_lc.contains(&hint_lc) { 30 } else { 0 };
        let total = app_score + hint_score;
        if best.is_none_or(|(b, _)| total > b) {
            best = Some((total, w.hwnd));
        }
    }
    best.map(|(_, h)| h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: u32, app: &str, at: i64) -> NotifItem {
        NotifItem { id, aumid: format!("{app}.id"), app: app.into(), title: format!("t{id}"), body: String::new(), at_ms: at, avatar: None }
    }

    #[test]
    fn upsert_reports_new_only_once() {
        let mut s = NotifStore::default();
        assert!(s.upsert(n(1, "Mail", 10)));
        assert!(!s.upsert(n(1, "Mail", 10)));
        assert_eq!(s.items.len(), 1);
    }

    #[test]
    fn grouped_orders_apps_by_newest() {
        let mut s = NotifStore::default();
        for x in [n(1, "Mail", 10), n(2, "Chat", 30), n(3, "Mail", 20)] {
            s.upsert(x);
        }
        let g = s.grouped();
        assert_eq!(g.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(), ["Chat", "Mail"]);
        assert_eq!(g[1].1.iter().map(|i| i.id).collect::<Vec<_>>(), [3, 1]);
    }

    #[test]
    fn sync_drops_missing() {
        let mut s = NotifStore::default();
        s.upsert(n(1, "Mail", 10));
        s.upsert(n(2, "Mail", 20));
        s.sync(&HashSet::from([2]));
        assert_eq!(s.items.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn clear_returns_every_id() {
        let mut s = NotifStore::default();
        s.upsert(n(1, "Mail", 10));
        s.upsert(n(2, "Chat", 20));
        let mut ids = s.clear();
        ids.sort();
        assert_eq!(ids, [1, 2]);
        assert!(s.items.is_empty());
    }

    #[test]
    fn muting_adds_an_app_once() {
        let m = muted_with(&["Mail".to_string()], "mail");
        assert_eq!(m, ["Mail"]);
        assert_eq!(muted_with(&m, "Teams"), ["Mail", "Teams"]);
    }

    #[test]
    fn muted_match_is_case_insensitive() {
        let muted = ["WhatsApp".to_string()];
        assert!(is_muted("whatsapp", &muted));
        assert!(!is_muted("WhatsApp Beta", &muted));
    }

    #[test]
    fn picks_matching_window_by_aumid_exe_and_hint() {
        use crate::taskbar::tasks::TaskWindow;
        let wins = vec![
            TaskWindow { hwnd: 10, title: "OtherRepo - Antigravity".into(), aumid: None, exe: r"C:\Apps\Antigravity.exe".into() },
            TaskWindow { hwnd: 20, title: "DATN - Antigravity".into(), aumid: None, exe: r"C:\Apps\Antigravity.exe".into() },
            TaskWindow { hwnd: 30, title: "Zalo".into(), aumid: None, exe: r"C:\Apps\Zalo.exe".into() },
            TaskWindow { hwnd: 40, title: "Inbox - Mail".into(), aumid: Some("Microsoft.Mail".into()), exe: String::new() },
        ];
        assert_eq!(pick_target_hwnd(&wins, "", "Antigravity", "DATN"), Some(20));
        assert_eq!(pick_target_hwnd(&wins, "Zalo.Desktop", "Zalo", "Tin nhắn mới"), Some(30));
        assert_eq!(pick_target_hwnd(&wins, "Microsoft.Mail", "Mail", "Hello"), Some(40));
        assert_eq!(pick_target_hwnd(&wins, "", "Telegram", "Hi"), None);
    }

    #[test]
    fn extracts_first_safe_http_url_from_notification() {
        assert_eq!(
            extract_first_url("Họp nhóm", "Vào phòng tại (https://meet.google.com/abc-defg-hij).").as_deref(),
            Some("https://meet.google.com/abc-defg-hij")
        );
        assert_eq!(extract_first_url("Cảnh báo", "file:///C:/Windows/win.ini"), None);
        assert_eq!(extract_first_url("Chào", "Không có liên kết"), None);
    }
}
