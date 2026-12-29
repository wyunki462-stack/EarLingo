//! 翻译提示词、译文清理、目标语言判断（与旧版逻辑一致）。
pub fn build_system_prompt(target_name: &str) -> String {
    let tgt = if target_name.trim().is_empty() { "简体中文" } else { target_name.trim() };
    format!(
        "你是专业的影视字幕翻译。把【待翻译文本】翻译成自然、口语化的{tgt}，适合直接作为视频字幕显示。\n\
要求：\n\
1. 只输出{tgt}译文，不要解释、不要加引号，不要输出原文或注音。\n\
2. 忠实原意、语气自然，句子简短通顺；人名、地名、专有名词使用常见译法。\n\
3. 如果原文本身就是{tgt}，直接原样输出，不要改写。\n\
4. 日语等语言常省略主语，请根据语境自然补全，不要漏译信息。\n\
5. 输入可能是长句中按说话停顿切出来的一小段（从句或短语）。只翻译给出的这一段，不要自行续写后文，\
也不要因为片段不完整而拒译；可参考【上文语境】保持人称、语气连贯。"
    )
}

fn is_kana(c: char) -> bool {
    ('\u{3040}'..='\u{30ff}').contains(&c)
}
fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}
fn is_latin(c: char) -> bool {
    c.is_ascii_alphabetic()
}

pub fn clean_translation(text: &str) -> String {
    let mut t = text.trim().to_string();
    // 去掉 <think>...</think>
    while let (Some(a), Some(b)) = (t.find("<think>"), t.find("</think>")) {
        if b > a {
            t.replace_range(a..b + 8, "");
        } else {
            break;
        }
    }
    t = t.trim().to_string();
    // 去掉行首 “译文：/ 中文：/ Translation:” 等标签
    for label in ["中文：", "中文:", "英文：", "英文:", "译文：", "译文:", "翻译：", "翻译:", "字幕：", "字幕:", "Translation:", "translation:"] {
        if let Some(rest) = t.strip_prefix(label) {
            t = rest.trim_start().to_string();
            break;
        }
    }
    let mut out = String::new();
    for line in t.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(l);
    }
    let mut t = out.trim().to_string();
    let chars: Vec<char> = t.chars().collect();
    if chars.len() >= 2 {
        let first = chars[0];
        let last = *chars.last().unwrap();
        let open = ['"', '“', '\'', '‘', '「', '『'];
        let close = ['"', '”', '\'', '’', '」', '』'];
        if open.contains(&first) && close.contains(&last) {
            t = chars[1..chars.len() - 1].iter().collect::<String>().trim().to_string();
        }
    }
    t.replace("**", "").trim().to_string()
}

pub fn is_already_target(text: &str, language: &str, target_code: &str) -> bool {
    let lang = language.trim().to_ascii_lowercase();
    let tgt = target_code.trim();
    if tgt == "zh-TW" {
        return false;
    }
    if tgt == "zh-CN" {
        if lang == "zh" {
            return true;
        }
        if lang == "ja" || lang == "en" {
            return false;
        }
        let mut has_cjk = false;
        for c in text.chars() {
            if is_kana(c) || is_latin(c) {
                return false;
            }
            if is_cjk(c) {
                has_cjk = true;
            }
        }
        return has_cjk;
    }
    let base = tgt.split('-').next().unwrap_or("").to_ascii_lowercase();
    if !lang.is_empty() && lang != "auto" {
        return lang.split('-').next().unwrap_or("") == base;
    }
    false
}

/// whisper 自动检测返回的英文语言名 → 语言代码
pub fn normalize_whisper_language(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    let code = match n.as_str() {
        "english" | "en" => "en",
        "japanese" | "ja" => "ja",
        "chinese" | "zh" => "zh",
        "korean" | "ko" => "ko",
        "spanish" | "es" => "es",
        "french" | "fr" => "fr",
        "german" | "de" => "de",
        "russian" | "ru" => "ru",
        "portuguese" | "pt" => "pt",
        "vietnamese" | "vi" => "vi",
        "thai" | "th" => "th",
        "indonesian" | "id" => "id",
        "arabic" | "ar" => "ar",
        _ => {
            if n.len() >= 2 {
                return n[..2].to_string();
            }
            "en"
        }
    };
    code.to_string()
}
