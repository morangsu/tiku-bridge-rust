use regex::Regex;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::HashMap;

pub const LETTERS: &str = "ABCDEFGHIJ";

const CORRECT_WORDS: &[&str] = &["是", "对", "正确", "确定", "√", "对的", "是的", "正确的", "true", "t", "yes", "1", "✓"];
const INCORRECT_WORDS: &[&str] = &["非", "否", "错", "错误", "×", "x", "错的", "不对", "不正确", "不是", "false", "f", "no", "0", "✗"];

pub fn norm(s: &str) -> String {
    let mut out = String::new();
    for c in s.trim().to_lowercase().chars() {
        let c = if ('\u{FF21}'..='\u{FF3A}').contains(&c)
            || ('\u{FF41}'..='\u{FF5A}').contains(&c)
            || ('\u{FF10}'..='\u{FF19}').contains(&c)
        {
            char::from_u32(c as u32 - 65248).unwrap_or(c)
        } else if c == '\u{FF05}' {
            '%'
        } else {
            c
        };
        if ('\u{2E80}'..='\u{9FFF}').contains(&c)
            || ('\u{F900}'..='\u{FAFF}').contains(&c)
            || c.is_ascii_alphanumeric()
        {
            out.push(c);
        }
    }
    out
}

pub fn remove_redundant(s: &str) -> String {
    let s = s.trim();
    let re1 = Regex::new(r"^[A-Z][^A-Za-z0-9\u{2E80}-\u{9FFF}]+([A-Za-z0-9\u{2E80}-\u{9FFF}]+)").unwrap();
    let s = re1.replace(s, "$1");
    let re2 = Regex::new(r"^[A-Z]([\u{2E80}-\u{9FFF}][A-Za-z0-9\u{2E80}-\u{9FFF}]*)").unwrap();
    let s = re2.replace(&s, "$1");
    let re3 = Regex::new(r"^(\d{1,3})[.、)．]\s*").unwrap();
    let s = re3.replace(&s, "");
    s.to_string()
}

pub fn dice(a: &str, b: &str) -> f64 {
    if a.is_empty() || b.is_empty() { return 0.0; }
    if a == b { return 1.0; }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.len() < 2 || bc.len() < 2 { return 0.0; }
    let mut bigrams: HashMap<String, usize> = HashMap::new();
    for i in 0..ac.len() - 1 {
        let g: String = ac[i..i + 2].iter().collect();
        *bigrams.entry(g).or_insert(0) += 1;
    }
    let mut hit = 0usize;
    for i in 0..bc.len() - 1 {
        let g: String = bc[i..i + 2].iter().collect();
        if let Some(c) = bigrams.get_mut(&g) {
            if *c > 0 { *c -= 1; hit += 1; }
        }
    }
    2.0 * hit as f64 / (ac.len() + bc.len() - 2) as f64
}

pub fn sha1_hex(s: &str) -> String {
    let mut h = Sha1::new();
    h.update(s.as_bytes());
    let out = h.finalize();
    let mut hex = String::with_capacity(out.len() * 2);
    for b in out { hex.push_str(&format!("{:02x}", b)); }
    hex
}

pub fn to_array(options: &str) -> Vec<String> {
    options.lines().map(|s| s.trim()).filter(|s| !s.is_empty()).map(|s| s.to_string()).collect()
}

fn loose(s: &str) -> String {
    s.trim().to_lowercase().chars()
        .filter(|c| !c.is_whitespace() && !".。:：,，;；!！".contains(*c))
        .collect()
}

fn word_hit(text: &str, words: &[&str]) -> bool {
    let t = loose(&remove_redundant(text));
    words.iter().any(|w| loose(w) == t)
}

pub fn judgement_like(options: &[String]) -> bool {
    options.len() == 2
        && options.iter().any(|o| word_hit(o, CORRECT_WORDS))
        && options.iter().any(|o| word_hit(o, INCORRECT_WORDS))
}

pub fn effective_type(qtype: &str, options: &[String]) -> &'static str {
    let t = qtype.to_lowercase();
    if t == "judgement" { return "judgement"; }
    if t == "multiple" { return "multiple"; }
    if t == "single" { return if judgement_like(options) { "judgement" } else { "single" }; }
    if t == "completion" || t == "completion_choice" || t == "short_answer" { return "completion"; }
    if judgement_like(options) { return "judgement"; }
    if options.is_empty() { return "completion"; }
    if options.len() > 1 { return "single"; }
    "completion"
}

pub fn count_blanks(title: &str) -> usize {
    let re = Regex::new(r"(?:_{2,}|＿{2,}|（\s*）|\(\s*\)|【\s*】|\[\s*\]|﹍{2,})").unwrap();
    re.find_iter(title).count()
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub kind: &'static str,
    pub blanks: usize,
}

pub fn plan_for(qtype: &str, options: &[String], title: &str) -> Plan {
    let eff = effective_type(qtype, options);
    if eff == "single" { return Plan { kind: "single", blanks: 0 }; }
    if eff == "multiple" { return Plan { kind: "multiple", blanks: 0 }; }
    if eff == "judgement" { return Plan { kind: "judgement", blanks: 0 }; }
    let t = qtype.to_lowercase();
    let blanks = count_blanks(title);
    if t == "completion_choice" { return Plan { kind: "single", blanks }; }
    if t == "completion" {
        if blanks >= 2 { return Plan { kind: "fill_multi", blanks }; }
        if blanks == 1 { return Plan { kind: "fill_single", blanks }; }
        return Plan { kind: "essay", blanks: 0 };
    }
    Plan { kind: "essay", blanks: 0 }
}

/// 系统提示独立于题目，放在 system 消息中；思考模式会把推理写进 reasoning_content，
/// 最终 content 只需要严格 JSON。
pub fn build_system_prompt() -> &'static str {
    "你是一名严谨的考试答题助手。请仔细审题，逐项分析选项，必要时验算，再给出最终答案。最终只输出题目要求的 JSON，不要输出思考过程、解释、Markdown 或代码块。"
}

/// OCS 传入的 options 往往已带 "A. " 前缀；提示词里会重新编号，这里只去掉旧标签，避免出现 "A. A. xxx"。
fn without_option_label(option: &str) -> &str {
    let t = option.trim();
    let mut it = t.char_indices();
    let Some((_, first)) = it.next() else { return t; };
    if !first.is_ascii_alphabetic() { return t; }
    let Some((idx, second)) = it.next() else { return t; };
    if matches!(second, '.' | '．' | '、' | ')' | '）' | ':' | '：') || second.is_whitespace() {
        return t[idx + second.len_utf8()..].trim_start();
    }
    t
}

pub fn build_prompt(title: &str, options: &[String], qtype: &str, has_images: bool) -> String {
    let plan = plan_for(qtype, options, title);
    let label = match plan.kind {
        "single" => "单选题",
        "multiple" => "多选题",
        "judgement" => "判断题",
        "fill_multi" | "fill_single" => "填空题",
        _ => "问答题/简答题",
    };
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("请解答下面的{}。", label));
    lines.push("只输出一个 JSON 对象，不要输出解释、推理过程、Markdown 或代码块。".to_string());
    lines.push(String::new());
    lines.push(format!("题目：{}", title));
    if !options.is_empty() {
        lines.push("选项：".to_string());
        for (i, o) in options.iter().enumerate() {
            let letter = LETTERS.chars().nth(i).unwrap_or('?');
            lines.push(format!("{}. {}", letter, without_option_label(o)));
        }
    }
    lines.push(String::new());
    lines.push("输出 JSON 格式：".to_string());
    match plan.kind {
        "single" => {
            lines.push("{\"a\":\"B\"}".to_string());
            lines.push("其中 a 为一个选项字母（A/B/C/...），只选最符合题意的一个。".to_string());
        }
        "multiple" => {
            lines.push("{\"a\":[\"A\",\"C\"]}".to_string());
            lines.push("其中 a 为所有正确选项字母组成的数组；即使只有一个正确选项也要用数组。".to_string());
        }
        "judgement" => {
            lines.push("{\"a\":\"对\"} 或 {\"a\":\"错\"}".to_string());
            lines.push("其中 a 只能为“对”或“错”。".to_string());
        }
        "fill_multi" => {
            lines.push("{\"a\":[\"第一空答案\",\"第二空答案\"]}".to_string());
            lines.push(format!("题目共有 {} 个空，请给出 {} 个答案。", plan.blanks, plan.blanks));
            lines.push("按空的先后顺序填入数组，数组长度必须与空数相同。".to_string());
        }
        "fill_single" => {
            lines.push("{\"a\":\"这一空的答案\"}".to_string());
            lines.push("只给一个字符串。".to_string());
        }
        _ => {
            lines.push("{\"a\":\"完整答案\"}".to_string());
            lines.push("把全部答案写在一个字符串里，不要拆成多个数组元素；多小问用换行分隔。".to_string());
        }
    }
    lines.push("不要输出 null；即使不确定也要给出最可能的答案。".to_string());
    if has_images { lines.push("题目附带了图片，请结合图片内容作答。".to_string()); }
    lines.join("\n")
}

fn extract_balanced(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    let mut in_str = false;
    let mut esc = false;
    for (i, c) in text.char_indices() {
        if in_str {
            if esc { esc = false; }
            else if c == '\\' { esc = true; }
            else if c == '"' { in_str = false; }
            continue;
        }
        if c == '"' { in_str = true; continue; }
        if c == '{' || c == '[' {
            if depth == 0 { start = Some(i); }
            depth += 1;
        } else if c == '}' || c == ']' {
            if depth > 0 {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        let end = i + c.len_utf8();
                        out.push(text[s..end].to_string());
                    }
                }
            }
        }
    }
    out
}

pub fn extract_answer(text: &str) -> Option<Value> {
    let t = text.trim();
    if t.is_empty() { return None; }
    let re_start = Regex::new(r"^\x60\x60\x60(?:json)?\s*").unwrap();
    let re_end = Regex::new(r"\s*\x60\x60\x60$").unwrap();
    let t = re_start.replace(t, "");
    let t = re_end.replace(&t, "");
    let t = t.trim();
    if let Ok(v) = serde_json::from_str::<Value>(t) { return Some(v); }
    for c in extract_balanced(t) {
        if let Ok(v) = serde_json::from_str::<Value>(&c) { return Some(v); }
    }
    let re = Regex::new(r"(?:答案|选项)\s*[:：是]\s*([\s\S]+)$").unwrap();
    if let Some(c) = re.captures(t) {
        return Some(Value::String(c[1].trim().to_string()));
    }
    Some(Value::String(t.to_string()))
}

fn unwrap_value(v: Value) -> Value {
    let v = match v {
        Value::Array(mut arr) if arr.len() == 1 && arr[0].is_object() => arr.remove(0),
        other => other,
    };
    if let Value::Object(map) = &v {
        for k in ["a", "answer", "ans", "答案"] {
            if let Some(x) = map.get(k) { return x.clone(); }
        }
    }
    v
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn match_option(text: &str, options: &[String]) -> Option<usize> {
    let target = norm(&remove_redundant(text));
    if target.is_empty() { return None; }
    let norms: Vec<String> = options.iter().map(|o| norm(&remove_redundant(o))).collect();
    let mut best: Option<usize> = None;
    let mut best_score = 0.0f64;
    for (i, n) in norms.iter().enumerate() {
        if n.is_empty() { continue; }
        if n == &target { return Some(i); }
        let score = if n.contains(&target) || target.contains(n) { 0.95 } else { dice(n, &target) };
        if score > best_score { best_score = score; best = Some(i); }
    }
    if best_score >= 0.85 { best } else { None }
}

fn leading_letter(s: &str) -> Option<char> {
    let mut it = s.chars();
    let first = it.next()?;
    let up = first.to_ascii_uppercase();
    if !LETTERS.contains(up) { return None; }
    if let Some(next) = it.next() {
        if next.is_ascii_alphabetic() { return None; }
    }
    Some(up)
}

fn strip_answer_prefix(s: &str) -> String {
    let re = Regex::new(r"^.*?(?:答案|选项)\s*[:：是]\s*").unwrap();
    re.replace(s.trim(), "").trim().to_string()
}

pub fn normalize_single(options: &[String], raw: &Value) -> Option<String> {
    let v = unwrap_value(raw.clone());
    if v.is_null() { return None; }
    let v = match v { Value::Array(arr) => arr.first().cloned().unwrap_or(Value::Null), other => other };
    let s = strip_answer_prefix(&value_to_string(&v));
    if let Some(up) = leading_letter(&s) {
        if let Some(i) = LETTERS.find(up) {
            if i < options.len() { return Some(options[i].clone()); }
        }
    }
    match_option(&s, options).map(|i| options[i].clone())
}

pub fn normalize_multiple(options: &[String], raw: &Value) -> Option<String> {
    let v = unwrap_value(raw.clone());
    if v.is_null() { return None; }
    let mut v = v;
    if let Value::String(s) = &v {
        let s0 = strip_answer_prefix(s);
        match serde_json::from_str::<Value>(&s0) {
            Ok(parsed) if parsed.is_array() => { v = parsed; }
            _ => { v = Value::String(s0); }
        }
    }
    let mut idxs: Vec<usize> = Vec::new();
    if let Value::Array(arr) = v {
        for item in arr {
            let s = strip_answer_prefix(&value_to_string(&item));
            if let Some(up) = leading_letter(&s) {
                if let Some(i) = LETTERS.find(up) {
                    if i < options.len() { idxs.push(i); }
                }
                continue;
            }
            if let Some(i) = match_option(&s, options) { idxs.push(i); }
        }
    } else {
        let s = value_to_string(&v).trim().to_string();
        let re_letters = Regex::new(r"^[A-J](?:[\s,，、;；|/]*[A-J])*$").unwrap();
        if re_letters.is_match(&s) {
            let re_one = Regex::new(r"[A-J]").unwrap();
            for m in re_one.find_iter(&s.to_uppercase()) {
                if let Some(i) = LETTERS.find(m.as_str()) {
                    if i < options.len() { idxs.push(i); }
                }
            }
        } else {
            for part in s.split(|c| matches!(c, '|' | ',' | '，' | '、' | ';' | '；' | '\n')) {
                let part = part.trim();
                if !part.is_empty() {
                    if let Some(i) = match_option(part, options) { idxs.push(i); }
                }
            }
        }
    }
    idxs.sort_unstable();
    idxs.dedup();
    if idxs.is_empty() { return None; }
    let texts: Vec<String> = idxs.iter().filter_map(|&i| options.get(i).cloned()).collect();
    Some(serde_json::to_string(&texts).unwrap_or_else(|_| "[]".to_string()))
}

pub fn norm_judgement(raw: &Value) -> Option<String> {
    if let Value::Bool(b) = raw { return Some(if *b { "对" } else { "错" }.to_string()); }
    let v = unwrap_value(raw.clone());
    if v.is_null() { return None; }
    let s = loose(&remove_redundant(&strip_answer_prefix(&value_to_string(&v))));
    if s.is_empty() { return None; }
    if INCORRECT_WORDS.iter().any(|w| loose(w) == s) { return Some("错".to_string()); }
    if CORRECT_WORDS.iter().any(|w| loose(w) == s) { return Some("对".to_string()); }
    if s.contains("不正确") || s.contains("不对") || s.contains("错误") || s == "错" { return Some("错".to_string()); }
    if s.contains("正确") || s.contains("对的") || s == "对" { return Some("对".to_string()); }
    None
}

fn completion_items(raw: &Value) -> Option<Vec<String>> {
    let v = unwrap_value(raw.clone());
    if v.is_null() { return None; }
    let v = match v {
        Value::String(s) => {
            let s = s.trim().to_string();
            if s.is_empty() { return None; }
            match serde_json::from_str::<Value>(&s) {
                Ok(Value::Array(arr)) => Value::Array(arr),
                Ok(other) if !other.is_null() => Value::Array(vec![Value::String(value_to_string(&other))]),
                _ => Value::Array(vec![Value::String(s)]),
            }
        }
        other => other,
    };
    let arr = match v { Value::Array(a) => a, other => vec![other] };
    let items: Vec<String> = arr.iter().map(|x| value_to_string(x).trim().to_string()).filter(|s| !s.is_empty()).collect();
    if items.is_empty() { None } else { Some(items) }
}

pub fn normalize_completion_single(raw: &Value) -> Option<String> {
    let items = completion_items(raw)?;
    let joined = items.join("\n");
    Some(serde_json::to_string(&vec![joined]).unwrap_or_else(|_| "[]".to_string()))
}

pub fn normalize_completion_array(raw: &Value, expected: usize) -> Option<String> {
    let items = completion_items(raw)?;
    let n = expected.max(1);
    if items.len() == n { return Some(serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())); }
    if items.len() > n {
        let mut out: Vec<String> = items[..n - 1].to_vec();
        out.push(items[n - 1..].join("\n"));
        return Some(serde_json::to_string(&out).unwrap_or_else(|_| "[]".to_string()));
    }
    if items.len() == 1 && n > 1 {
        let parts: Vec<String> = items[0].split(|c| matches!(c, '|' | '｜' | '\n'))
            .map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        if parts.len() == n { return Some(serde_json::to_string(&parts).unwrap_or_else(|_| "[]".to_string())); }
    }
    None
}

pub fn parse_answer(qtype: &str, options: &[String], text: &str, title: &str) -> Option<String> {
    let raw = extract_answer(text)?;
    let plan = plan_for(qtype, options, title);
    match plan.kind {
        "single" => normalize_single(options, &raw),
        "multiple" => normalize_multiple(options, &raw),
        "judgement" => {
            let v = unwrap_value(raw.clone());
            if let Value::String(s) = &v {
                let t = s.trim();
                if t.len() == 1 && !options.is_empty() {
                    let up = t.to_uppercase();
                    if let Some(i) = LETTERS.find(up.as_str()) {
                        if let Some(opt) = options.get(i) { return norm_judgement(&Value::String(opt.clone())); }
                    }
                }
            }
            norm_judgement(&raw)
        }
        "fill_multi" => normalize_completion_array(&raw, plan.blanks),
        _ => normalize_completion_single(&raw),
    }
}#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opts(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn basic_norm() {
        assert_eq!(remove_redundant("A. 细胞膜"), "细胞膜");
        assert_eq!(norm("细胞膜（半透膜）！"), "细胞膜半透膜");
        assert_eq!(norm("ＡＢＣ１２３"), "abc123");
        assert_eq!(dice("abcd", "abcd"), 1.0);
    }

    #[test]
    fn type_detection() {
        assert_eq!(effective_type("single", &opts(&["对", "错"])), "judgement");
        assert_eq!(effective_type("single", &opts(&["甲", "乙", "丙"])), "single");
        assert_eq!(effective_type("multiple", &opts(&["甲", "乙", "丙"])), "multiple");
    }

    #[test]
    fn single_answers() {
        let o = opts(&["甲", "乙", "丙"]);
        assert_eq!(parse_answer("single", &o, "{\"a\":\"B\"}", ""), Some("乙".to_string()));
        assert_eq!(parse_answer("single", &o, "乙", ""), Some("乙".to_string()));
        assert_eq!(parse_answer("single", &o, "答案是 B", ""), Some("乙".to_string()));
        assert_eq!(parse_answer("single", &o, "{\"a\":\"Z\"}", ""), None);
    }

    #[test]
    fn multiple_answers() {
        let o = opts(&["甲", "乙", "丙"]);
        assert_eq!(parse_answer("multiple", &o, "{\"a\":[\"C\",\"A\"]}", ""), Some("[\"甲\",\"丙\"]".to_string()));
        assert_eq!(parse_answer("multiple", &o, "甲、丙", ""), Some("[\"甲\",\"丙\"]".to_string()));
    }

    #[test]
    fn judgement_answers() {
        assert_eq!(parse_answer("judgement", &opts(&["正确", "错误"]), "{\"a\":\"错\"}", ""), Some("错".to_string()));
        assert_eq!(parse_answer("judgement", &opts(&["对", "错"]), "B", ""), Some("错".to_string()));
    }

    #[test]
    fn completion_answers() {
        assert_eq!(parse_answer("completion", &[], "{\"a\":[\"北京\",\"2024\"]}", "首都是____，年份是____"), Some("[\"北京\",\"2024\"]".to_string()));
        assert_eq!(parse_answer("completion", &[], "北京", ""), Some("[\"北京\"]".to_string()));
        assert_eq!(parse_answer("completion", &[], "{\"a\":[\"第一点\",\"第二点\"]}", "何谓中药？"), Some("[\"第一点\\n第二点\"]".to_string()));
        assert_eq!(parse_answer("completion", &[], "{\"a\":\"完整答案\"}", "简述本草纲目"), Some("[\"完整答案\"]".to_string()));
    }

    #[test]
    fn prompt_rules() {
        let p = build_prompt("题干", &opts(&["甲", "乙"]), "single", false);
        assert!(p.contains("A. 甲"));
        assert!(p.contains("{\"a\":\"B\"}"));
        assert!(!p.contains("//"));
        assert!(!p.contains("null。") && p.contains("不要输出 null"));
        let e = build_prompt("简述题", &[], "completion", false);
        assert!(e.contains("问答题/简答题"));
        assert!(e.contains("完整答案"));
        let m = build_prompt("____和____", &[], "completion", false);
        assert!(m.contains("2 个空"));
    }

    #[test]
    fn prompt_strips_prelabelled_options_once() {
        let p = build_prompt("题干", &opts(&["A. 甲", "B、乙", "C）丙"]), "single", false);
        assert!(p.contains("A. 甲"));
        assert!(p.contains("B. 乙"));
        assert!(p.contains("C. 丙"));
        assert!(!p.contains("A. A."));
        assert!(!p.contains("B. B"));
        assert!(!p.contains("C. C"));
    }

    #[test]
    fn system_prompt_requires_json_only() {
        let s = build_system_prompt();
        assert!(s.contains("JSON"));
        assert!(s.contains("不要输出思考过程"));
    }

    #[test]
    fn fenced_code_block() {
        let f = char::from(96);
        let text = format!("{}json\n{{\"a\":\"A\"}}\n{}", f, f);
        assert_eq!(parse_answer("single", &opts(&["甲", "乙"]), &text, ""), Some("甲".to_string()));
    }

    #[test]
    fn sha1_stable() {
        assert_eq!(sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }
}
