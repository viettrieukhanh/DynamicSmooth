//! Extracts one-time verification/login codes (OTP) from notification text.

use std::collections::HashSet;

const OTP_KEYWORDS: [&str; 20] = [
    "otp",
    "code",
    "mã",
    "xác thực",
    "xác minh",
    "verification",
    "verify",
    "login",
    "sign in",
    "signin",
    "đăng nhập",
    "passcode",
    "pin",
    "2fa",
    "security",
    "bảo mật",
    "mật mã",
    "token",
    "one-time",
    "auth",
];

fn has_otp_keyword(lower: &str) -> bool {
    OTP_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn is_url_byte(b: u8) -> bool {
    !b.is_ascii_whitespace() && !matches!(b, b'<' | b'>' | b'"' | b'\'')
}

/// Masks `http://...` and `https://...` URLs with spaces so query/path digits are ignored.
fn mask_urls(s: &str) -> String {
    let mut bytes = s.as_bytes().to_vec();
    let lower = s.to_ascii_lowercase();
    for scheme in ["https://", "http://"] {
        let mut from = 0;
        while let Some(pos) = lower[from..].find(scheme) {
            let start = from + pos;
            let mut end = start + scheme.len();
            while end < bytes.len() && is_url_byte(bytes[end]) {
                end += 1;
            }
            for b in &mut bytes[start..end] {
                *b = b' ';
            }
            from = end;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn prev_char(s: &str, idx: usize) -> Option<char> {
    s[..idx].chars().next_back()
}

fn next_char(s: &str, idx: usize) -> Option<char> {
    s[idx..].chars().next()
}

fn is_valid_boundary(s: &str, start: usize, end: usize) -> bool {
    let prev = prev_char(s, start);
    let next = next_char(s, end);
    let prev_digit_before_sep = prev.is_some_and(|c| matches!(c, '.' | ','))
        && start >= 2
        && s[..start - 1].chars().next_back().is_some_and(|c| c.is_ascii_digit());
    let next_digit_after_sep = next.is_some_and(|c| matches!(c, '.' | ','))
        && s[end + 1..].chars().next().is_some_and(|c| c.is_ascii_digit());
    let bad_prev = prev_digit_before_sep || prev.is_some_and(|c| c.is_alphanumeric() || matches!(c, '+' | '$' | ':' | '/'));
    let bad_next = next_digit_after_sep || next.is_some_and(|c| c.is_alphanumeric() || matches!(c, '$' | ':' | '/' | '%' | '₫'));
    if bad_prev || bad_next {
        return false;
    }
    // Reject dates like 2026-12-28 or 28-12-2026 (adjacent '-' followed/preceded by digit), while allowing "G-123456".
    let prev_dash_digit = prev == Some('-') && start >= 2 && s[..start - 1].chars().next_back().is_some_and(|c| c.is_ascii_digit());
    let next_dash_digit = next == Some('-') && s[end + 1..].chars().next().is_some_and(|c| c.is_ascii_digit());
    if prev_dash_digit || next_dash_digit {
        return false;
    }
    // Reject currency suffix like "150000 vnd" or "150000 usd".
    let after = s[end..].trim_start().to_ascii_lowercase();
    if after.starts_with("vnd") || after.starts_with("usd") || after.starts_with("đ") {
        return false;
    }
    // Reject 4-digit years adjacent to date slashes or dashes.
    let digits_only_len = end - start;
    if digits_only_len == 4 {
        let val: u32 = s[start..end].parse().unwrap_or(0);
        if (1990..=2099).contains(&val) && (prev == Some('/') || next == Some('/') || prev == Some('-') || next == Some('-')) {
            return false;
        }
    }
    true
}

/// Extracts a 4–8 digit OTP / login code from notification `title` and `body`,
/// returning `None` when no auth keyword is present or only false positives appear.
pub fn extract_otp(title: &str, body: &str) -> Option<String> {
    let combined = format!("{title}\n{body}");
    let lower = combined.to_lowercase();
    if !has_otp_keyword(&lower) {
        return None;
    }

    let cleaned = mask_urls(&combined);
    let bytes = cleaned.as_bytes();
    let mut candidates: Vec<(usize, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut i = 0;

    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let first_end = i;

        // Allow a single '-' or ' ' split (e.g. "123-456" or "123 456").
        if i + 1 < bytes.len() && matches!(bytes[i], b'-' | b' ') && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let left_len = first_end - start;
            let right_len = j - (i + 1);
            let total_len = left_len + right_len;
            if (2..=4).contains(&left_len)
                && (2..=4).contains(&right_len)
                && (4..=8).contains(&total_len)
                && is_valid_boundary(&cleaned, start, j)
            {
                let code = format!("{}{}", &cleaned[start..first_end], &cleaned[i + 1..j]);
                if seen.insert(code.clone()) {
                    candidates.push((start, code));
                }
                i = j;
                continue;
            }
        }

        let len = first_end - start;
        if (4..=8).contains(&len) && is_valid_boundary(&cleaned, start, first_end) {
            let code = cleaned[start..first_end].to_string();
            if seen.insert(code.clone()) {
                candidates.push((start, code));
            }
        }
    }

    // Prefer 6-digit codes first, then 4..8 digit codes.
    candidates
        .iter()
        .find(|(_, c)| c.len() == 6)
        .or_else(|| candidates.first())
        .map(|(_, c)| c.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_common_otp_formats() {
        assert_eq!(extract_otp("GitHub", "Your verification code is 482910.").as_deref(), Some("482910"));
        assert_eq!(extract_otp("Google", "G-123456 is your Google verification code.").as_deref(), Some("123456"));
        assert_eq!(extract_otp("Vietcombank", "Ma OTP giao dich la 847291. Hieu luc 2 phut.").as_deref(), Some("847291"));
        assert_eq!(extract_otp("Zalo", "Mã xác thực đăng nhập: 591-304").as_deref(), Some("591304"));
        assert_eq!(extract_otp("Microsoft", "Use 4920 1831 to sign in to your account").as_deref(), Some("49201831"));
        assert_eq!(extract_otp("Bank", "Mã PIN: 4821").as_deref(), Some("4821"));
    }

    #[test]
    fn ignores_non_otp_messages_and_false_positives() {
        assert_eq!(extract_otp("Tin nhắn", "Hẹn gặp lúc 14:30 nhé"), None);
        assert_eq!(extract_otp("Đơn hàng", "Mã đơn hàng 2026/12/28 giá 150.000₫ đã giao"), None);
        assert_eq!(extract_otp("Xác thực", "Liên hệ +84901234567 hoặc 12:30 ngày 2026-12-28"), None);
        assert_eq!(extract_otp("Login", "Xem tại https://example.com/auth/482910"), None);
        assert_eq!(extract_otp("Security", "Số tiền 500000 VND đã chuyển"), None);
    }
}
