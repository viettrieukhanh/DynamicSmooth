//! Pure Vietnamese Unicode Telex input engine for the built-in Notes fallback.
//! Converts ASCII Telex sequences (`aa->â`, `s/f/r/x/j` tones, `dd->đ`, etc.)
//! immediately inside the current word before the caret, with double-key undo
//! for English words (`cool`, `see`, `ww`).

/// Vietnamese tone marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    None,
    Acute,    // sắc (s)
    Grave,    // huyền (f)
    Hook,     // hỏi (r)
    Tilde,    // ngã (x)
    DotBelow, // nặng (j)
}

/// Base vowel quality (ignoring case and tone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseVowel {
    A,
    ACircumflex, // â
    ABreve,      // ă
    E,
    ECircumflex, // ê
    I,
    O,
    OCircumflex, // ô
    OHorn,       // ơ
    U,
    UHorn,       // ư
    Y,
}

impl BaseVowel {
    fn has_diacritic(self) -> bool {
        matches!(
            self,
            Self::ACircumflex | Self::ABreve | Self::ECircumflex | Self::OCircumflex | Self::OHorn | Self::UHorn
        )
    }
}

/// All 12 Vietnamese base vowels × 6 tones (lowercase).
const VOWEL_TABLE: [(BaseVowel, [char; 6]); 12] = [
    (BaseVowel::A, ['a', 'á', 'à', 'ả', 'ã', 'ạ']),
    (BaseVowel::ACircumflex, ['â', 'ấ', 'ầ', 'ẩ', 'ẫ', 'ậ']),
    (BaseVowel::ABreve, ['ă', 'ắ', 'ằ', 'ẳ', 'ẵ', 'ặ']),
    (BaseVowel::E, ['e', 'é', 'è', 'ẻ', 'ẽ', 'ẹ']),
    (BaseVowel::ECircumflex, ['ê', 'ế', 'ề', 'ể', 'ễ', 'ệ']),
    (BaseVowel::I, ['i', 'í', 'ì', 'ỉ', 'ĩ', 'ị']),
    (BaseVowel::O, ['o', 'ó', 'ò', 'ỏ', 'õ', 'ọ']),
    (BaseVowel::OCircumflex, ['ô', 'ố', 'ồ', 'ổ', 'ỗ', 'ộ']),
    (BaseVowel::OHorn, ['ơ', 'ớ', 'ờ', 'ở', 'ỡ', 'ợ']),
    (BaseVowel::U, ['u', 'ú', 'ù', 'ủ', 'ũ', 'ụ']),
    (BaseVowel::UHorn, ['ư', 'ứ', 'ừ', 'ử', 'ữ', 'ự']),
    (BaseVowel::Y, ['y', 'ý', 'ỳ', 'ỷ', 'ỹ', 'ỵ']),
];

fn tone_index(t: Tone) -> usize {
    match t {
        Tone::None => 0,
        Tone::Acute => 1,
        Tone::Grave => 2,
        Tone::Hook => 3,
        Tone::Tilde => 4,
        Tone::DotBelow => 5,
    }
}

fn decompose_vowel(ch: char) -> Option<(BaseVowel, Tone, bool)> {
    let upper = ch.is_uppercase();
    let lower = ch.to_lowercase().next()?;
    for &(base, forms) in &VOWEL_TABLE {
        if let Some(idx) = forms.iter().position(|&f| f == lower) {
            let tone = match idx {
                1 => Tone::Acute,
                2 => Tone::Grave,
                3 => Tone::Hook,
                4 => Tone::Tilde,
                5 => Tone::DotBelow,
                _ => Tone::None,
            };
            return Some((base, tone, upper));
        }
    }
    None
}

fn compose_vowel(base: BaseVowel, tone: Tone, upper: bool) -> char {
    let lower = VOWEL_TABLE
        .iter()
        .find(|&&(b, _)| b == base)
        .map(|&(_, forms)| forms[tone_index(tone)])
        .unwrap_or('a');
    if upper {
        lower.to_uppercase().next().unwrap_or(lower)
    } else {
        lower
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphabetic()
}

fn word_start_before(text: &str, caret: usize) -> usize {
    let prefix = &text[..caret];
    let mut start = caret;
    for (idx, ch) in prefix.char_indices().rev() {
        if !is_word_char(ch) {
            break;
        }
        start = idx;
    }
    start
}

fn tone_from_key(c: char) -> Option<Tone> {
    match c.to_ascii_lowercase() {
        's' => Some(Tone::Acute),
        'f' => Some(Tone::Grave),
        'r' => Some(Tone::Hook),
        'x' => Some(Tone::Tilde),
        'j' => Some(Tone::DotBelow),
        'z' => Some(Tone::None),
        _ => None,
    }
}

/// Applies `ch` to the word ending at `caret` in `text`.
/// Returns `Some((replace_from_byte, new_word))` when the word changed via Telex,
/// or `None` when the caller should insert `ch` normally.
pub fn transform_word(text: &str, caret: usize, ch: char) -> Option<(usize, String)> {
    if !ch.is_ascii_alphabetic() || caret > text.len() || !text.is_char_boundary(caret) {
        return None;
    }
    let start = word_start_before(text, caret);
    let word = &text[start..caret];
    let mut chars: Vec<char> = word.chars().collect();
    let lower = ch.to_ascii_lowercase();

    // 1. Standalone / double-w / modifier `w`
    if lower == 'w' {
        if let Some(res) = apply_w(&mut chars, ch) {
            return Some((start, res));
        }
        // `w` after consonant or empty word becomes `ư` / `Ư`.
        chars.push(if ch.is_uppercase() { 'Ư' } else { 'ư' });
        return Some((start, chars.into_iter().collect()));
    }

    if chars.is_empty() {
        return None;
    }

    // 2. `dd` -> `đ` / `đd` -> `dd`
    if lower == 'd' {
        if let Some(&last) = chars.last() {
            if last == 'd' || last == 'D' {
                chars.pop();
                chars.push(if last == 'D' { 'Đ' } else { 'đ' });
                return Some((start, chars.into_iter().collect()));
            }
            if last == 'đ' || last == 'Đ' {
                chars.pop();
                chars.push(if last == 'Đ' { 'D' } else { 'd' });
                chars.push(ch);
                return Some((start, chars.into_iter().collect()));
            }
        }
    }

    // 3. Circumflex doubles (`aa->â`, `ee->ê`, `oo->ô`) and double-key undo (`âa->aa`).
    if matches!(lower, 'a' | 'e' | 'o') {
        if let Some(res) = apply_double_vowel(&mut chars, lower, ch) {
            return Some((start, res));
        }
    }

    // 4. Tone marks (`s`, `f`, `r`, `x`, `j`, `z`).
    if let Some(tone) = tone_from_key(lower) {
        if let Some(res) = apply_tone(&mut chars, tone, ch) {
            return Some((start, res));
        }
    }

    // 5. Normal letter added to a word that already has a tone: keep tone on optimal vowel.
    if has_any_tone(&chars) {
        chars.push(ch);
        rebalance_tone(&mut chars);
        return Some((start, chars.into_iter().collect()));
    }

    None
}

fn apply_w(chars: &mut Vec<char>, raw_w: char) -> Option<String> {
    let last = *chars.last()?;
    if let Some((base, tone, upper)) = decompose_vowel(last) {
        let new_base = match base {
            BaseVowel::A => Some(BaseVowel::ABreve),
            BaseVowel::O => Some(BaseVowel::OHorn),
            BaseVowel::U => Some(BaseVowel::UHorn),
            // Double-w undo: `ăw -> aw`, `ơw -> ow`, `ưw -> uw` (or standalone `ư -> w` if no other vowel? handled below).
            BaseVowel::ABreve => {
                *chars.last_mut()? = compose_vowel(BaseVowel::A, tone, upper);
                chars.push(raw_w);
                return Some(chars.iter().collect());
            }
            BaseVowel::OHorn => {
                *chars.last_mut()? = compose_vowel(BaseVowel::O, tone, upper);
                chars.push(raw_w);
                return Some(chars.iter().collect());
            }
            BaseVowel::UHorn => {
                let len = chars.len();
                let after_qu_or_vowel = len >= 2 && decompose_vowel(chars[len - 2]).is_some();
                if tone == Tone::None && !after_qu_or_vowel && len == 1 {
                    chars.pop();
                    chars.push(if upper { raw_w.to_ascii_uppercase() } else { raw_w.to_ascii_lowercase() });
                } else {
                    *chars.last_mut()? = compose_vowel(BaseVowel::U, tone, upper);
                    chars.push(raw_w);
                }
                return Some(chars.iter().collect());
            }
            _ => None,
        };
        if let Some(nb) = new_base {
            *chars.last_mut()? = compose_vowel(nb, tone, upper);
            // `uow` -> `ươ` (except after `q`, e.g. `quow` -> `quơ`).
            let len = chars.len();
            if nb == BaseVowel::OHorn && len >= 2 {
                let is_qu = len >= 3 && chars[len - 3].eq_ignore_ascii_case(&'q');
                if !is_qu {
                    if let Some((BaseVowel::U, u_tone, u_upper)) = decompose_vowel(chars[len - 2]) {
                        chars[len - 2] = compose_vowel(BaseVowel::UHorn, u_tone, u_upper);
                    }
                }
            }
            rebalance_tone(chars);
            return Some(chars.iter().collect());
        }
    }
    None
}

fn apply_double_vowel(chars: &mut Vec<char>, lower: char, raw: char) -> Option<String> {
    // Look at the last vowel in the vowel cluster (skipping trailing consonant if user typed e.g. `caan` -> no, `aa` or `a` at end, or `â` followed by same vowel).
    // Check last char first, then also check vowel before 1 trailing consonant (`t + i + e + n`? no, in Telex `tieen` is adjacent; `t i e n e`? keep adjacent or within vowel run so English doesn't misfire!).
    // Search within trailing vowel cluster (from end of word back to first consonant).
    let mut v_idx = None;
    for idx in (0..chars.len()).rev() {
        let Some((base, _, _)) = decompose_vowel(chars[idx]) else {
            // Stop scanning past a consonant to avoid turning `abca` into `âbc`.
            break;
        };
        let matches_target = matches!(
            (lower, base),
            ('a', BaseVowel::A | BaseVowel::ACircumflex)
                | ('e', BaseVowel::E | BaseVowel::ECircumflex)
                | ('o', BaseVowel::O | BaseVowel::OCircumflex)
        );
        if matches_target {
            v_idx = Some(idx);
            break;
        }
    }
    let idx = v_idx?;
    let (base, tone, upper) = decompose_vowel(chars[idx])?;
    match (lower, base) {
        ('a', BaseVowel::A) => chars[idx] = compose_vowel(BaseVowel::ACircumflex, tone, upper),
        ('e', BaseVowel::E) => chars[idx] = compose_vowel(BaseVowel::ECircumflex, tone, upper),
        ('o', BaseVowel::O) => chars[idx] = compose_vowel(BaseVowel::OCircumflex, tone, upper),
        ('a', BaseVowel::ACircumflex) => {
            chars[idx] = compose_vowel(BaseVowel::A, tone, upper);
            chars.push(raw);
            return Some(chars.iter().collect());
        }
        ('e', BaseVowel::ECircumflex) => {
            chars[idx] = compose_vowel(BaseVowel::E, tone, upper);
            chars.push(raw);
            return Some(chars.iter().collect());
        }
        ('o', BaseVowel::OCircumflex) => {
            chars[idx] = compose_vowel(BaseVowel::O, tone, upper);
            chars.push(raw);
            return Some(chars.iter().collect());
        }
        _ => return None,
    }
    rebalance_tone(chars);
    Some(chars.iter().collect())
}

fn vowel_cluster_indices(chars: &[char]) -> (Vec<usize>, bool) {
    let mut indices = Vec::new();
    let mut i = 0;
    // Skip `qu` onset `u` if followed by another vowel.
    if chars.len() >= 3
        && chars[0].eq_ignore_ascii_case(&'q')
        && decompose_vowel(chars[1]).is_some_and(|(b, _, _)| b == BaseVowel::U)
        && decompose_vowel(chars[2]).is_some()
    {
        i = 2;
    } else if chars.len() >= 3
        && chars[0].eq_ignore_ascii_case(&'g')
        && decompose_vowel(chars[1]).is_some_and(|(b, _, _)| b == BaseVowel::I)
        && decompose_vowel(chars[2]).is_some()
    {
        // Skip `gi` onset `i` when followed by another vowel (e.g. `già`, `giữa`).
        i = 2;
    }

    while i < chars.len() && decompose_vowel(chars[i]).is_none() {
        i += 1;
    }
    while i < chars.len() && decompose_vowel(chars[i]).is_some() {
        indices.push(i);
        i += 1;
    }
    let has_coda = i < chars.len();
    (indices, has_coda)
}

fn pick_tone_target(chars: &[char]) -> Option<usize> {
    let (v_idxs, has_coda) = vowel_cluster_indices(chars);
    if v_idxs.is_empty() {
        return None;
    }
    // Prefer vowel with diacritic (`â, ă, ê, ô, ơ, ư`). For `ươ`, pick `ơ` (last with diacritic).
    if let Some(&idx) = v_idxs
        .iter()
        .rev()
        .find(|&&i| decompose_vowel(chars[i]).is_some_and(|(b, _, _)| b.has_diacritic()))
    {
        return Some(idx);
    }
    match v_idxs.len() {
        1 => Some(v_idxs[0]),
        2 => Some(if has_coda { v_idxs[1] } else { v_idxs[0] }),
        _ => Some(v_idxs[1]),
    }
}

fn current_word_tone(chars: &[char]) -> Option<(usize, Tone)> {
    chars.iter().enumerate().find_map(|(i, &c)| {
        let (_, tone, _) = decompose_vowel(c)?;
        (tone != Tone::None).then_some((i, tone))
    })
}

fn has_any_tone(chars: &[char]) -> bool {
    current_word_tone(chars).is_some()
}

fn clear_all_tones(chars: &mut [char]) {
    for c in chars.iter_mut() {
        if let Some((b, t, u)) = decompose_vowel(*c) {
            if t != Tone::None {
                *c = compose_vowel(b, Tone::None, u);
            }
        }
    }
}

fn rebalance_tone(chars: &mut [char]) {
    let Some((_, tone)) = current_word_tone(chars) else { return };
    clear_all_tones(chars);
    if let Some(target) = pick_tone_target(chars) {
        if let Some((b, _, u)) = decompose_vowel(chars[target]) {
            chars[target] = compose_vowel(b, tone, u);
        }
    }
}

fn apply_tone(chars: &mut Vec<char>, tone: Tone, raw: char) -> Option<String> {
    let target = pick_tone_target(chars)?;
    let existing = current_word_tone(chars).map(|(_, t)| t);

    if tone == Tone::None {
        // `z` clears tone; if no tone was set, let raw `z` pass through.
        existing?;
        clear_all_tones(chars);
        return Some(chars.iter().collect());
    }

    if existing == Some(tone) {
        // Pressing the same tone key again undoes the tone and inserts raw letter (`boss`, `off`).
        clear_all_tones(chars);
        chars.push(raw);
        return Some(chars.iter().collect());
    }

    clear_all_tones(chars);
    let (b, _, u) = decompose_vowel(chars[target])?;
    chars[target] = compose_vowel(b, tone, u);
    Some(chars.iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_telex(seq: &str) -> String {
        let mut buf = String::new();
        for ch in seq.chars() {
            let caret = buf.len();
            if let Some((from, rep)) = transform_word(&buf, caret, ch) {
                buf.replace_range(from..caret, &rep);
            } else {
                buf.push(ch);
            }
        }
        buf
    }

    #[test]
    fn converts_standard_vietnamese_telex_words() {
        assert_eq!(type_telex("tiengs"), "tiéng");
        assert_eq!(type_telex("tieengs"), "tiếng");
        assert_eq!(type_telex("Vieetj"), "Việt");
        assert_eq!(type_telex("dduowngf"), "đường");
        assert_eq!(type_telex("nguowif"), "người");
        assert_eq!(type_telex("ddi"), "đi");
        assert_eq!(type_telex("quas"), "quá");
        assert_eq!(type_telex("giaf"), "già");
        assert_eq!(type_telex("gif"), "gì");
        assert_eq!(type_telex("giuwax"), "giữa");
        assert_eq!(type_telex("hoaf"), "hòa");
        assert_eq!(type_telex("muaf"), "mùa");
        assert_eq!(type_telex("DDang"), "Đang");
    }

    #[test]
    fn preserves_tone_undo_and_double_key_undo_for_english() {
        assert_eq!(type_telex("tieesng"), "tiếng");
        assert_eq!(type_telex("tieengsz"), "tiêng");
        assert_eq!(type_telex("quiz"), "quiz");
        assert_eq!(type_telex("boss"), "bos");
        assert_eq!(type_telex("coool"), "cool");
        assert_eq!(type_telex("ww"), "w");
        assert_eq!(type_telex("w"), "ư");
    }

    #[test]
    fn converts_inside_existing_sentence_at_caret() {
        let buf = "Chào bạn ";
        assert_eq!(transform_word(buf, buf.len(), 'd'), None);
        let buf2 = "Gõ tiêng";
        let (from, rep) = transform_word(buf2, buf2.len(), 's').unwrap();
        assert_eq!(&buf2[..from], "Gõ ");
        assert_eq!(rep, "tiếng");
    }
}
