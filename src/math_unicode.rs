//! Deterministic conversion of stray LaTeX math spans (`$...$`, `$$...$$`, `\(...\)`, `\[...\]`)
//! into plain Unicode mathematical notation so translated prose never leaks raw LaTeX syntax.

/// Convert inline or display LaTeX math spans inside `text` to plain Unicode.
/// Preserves literal currency (e.g. `$100`, `$50 and $60`), BabelDOC placeholders (`[[BD_F_1]]`),
/// Zotero term annotations (`[[中文|English]]`), and sentence alignment tags (`<s1>...</s1>`).
pub(crate) fn normalize_math_to_unicode(text: &str) -> String {
    if !text.contains('$') && !text.contains(r"\(") && !text.contains(r"\[") {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        // 1. Display math: $$...$$
        if i + 1 < len && bytes[i] == b'$' && bytes[i + 1] == b'$' {
            if let Some(rel_end) = text[i + 2..].find("$$") {
                let inner = &text[i + 2..i + 2 + rel_end];
                if !inner.trim().is_empty() {
                    out.push_str(&convert_latex_expr(inner));
                    i = i + 2 + rel_end + 2;
                    continue;
                }
            }
        }

        // 2. Display math: \[...\]
        if i + 1 < len && bytes[i] == b'\\' && bytes[i + 1] == b'[' {
            if let Some(rel_end) = text[i + 2..].find(r"\]") {
                let inner = &text[i + 2..i + 2 + rel_end];
                if !inner.trim().is_empty() {
                    out.push_str(&convert_latex_expr(inner));
                    i = i + 2 + rel_end + 2;
                    continue;
                }
            }
        }

        // 3. Inline math: \(...\)
        if i + 1 < len && bytes[i] == b'\\' && bytes[i + 1] == b'(' {
            if let Some(rel_end) = text[i + 2..].find(r"\)") {
                let inner = &text[i + 2..i + 2 + rel_end];
                if !inner.trim().is_empty() {
                    out.push_str(&convert_latex_expr(inner));
                    i = i + 2 + rel_end + 2;
                    continue;
                }
            }
        }

        // 4. Inline math: $...$ (single dollar, not escaped, not currency)
        if bytes[i] == b'$' && (i == 0 || bytes[i - 1] != b'\\') {
            if let Some((end, inner)) = find_inline_dollar_math(text, i) {
                out.push_str(&convert_latex_expr(inner));
                i = end;
                continue;
            }
        }

        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn find_inline_dollar_math(text: &str, start: usize) -> Option<(usize, &str)> {
    let rest = &text[start + 1..];
    let bytes = rest.as_bytes();
    let mut j = 0;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'\n' {
            return None;
        }
        if b == b'$' && (j == 0 || bytes[j - 1] != b'\\') {
            // Do not match `$$` as an empty inline math span.
            if j == 0 {
                return None;
            }
            let inner = &rest[..j];
            if looks_like_latex_math(inner) {
                return Some((start + 1 + j + 1, inner));
            }
            return None;
        }
        j += 1;
    }
    None
}

fn looks_like_latex_math(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Reject currency spans like `$100` ... `$200` (e.g., "100 to " or "50,000 and ")
    let starts_with_digit = trimmed.chars().next().is_some_and(|c| c.is_ascii_digit());
    let has_math_syntax = trimmed.contains('\\')
        || trimmed.contains('_')
        || trimmed.contains('^')
        || trimmed.contains('=')
        || trimmed.contains('<')
        || trimmed.contains('>')
        || trimmed.contains('∈')
        || trimmed.contains('≤')
        || trimmed.contains('≥')
        || trimmed.contains('≠')
        || trimmed.contains('±')
        || trimmed.contains('×')
        || trimmed.contains('·');
    if starts_with_digit && !has_math_syntax {
        return false;
    }
    // Reject multi-word prose accidentally caught between two `$` signs.
    if trimmed.chars().any(|c| matches!(c as u32, 0x4E00..=0x9FFF)) && !trimmed.contains('\\') {
        return false;
    }
    if has_math_syntax {
        return true;
    }
    // Single-letter or short identifier / function call like `$t$`, `$i$`, `$f(x)$`, `$x + y$`
    let word_count = trimmed.split_whitespace().count();
    if word_count == 1 && trimmed.len() <= 24 {
        let has_alpha = trimmed.chars().any(|c| c.is_alphabetic());
        if has_alpha
            && trimmed.chars().all(|c| {
                c.is_alphanumeric()
                    || matches!(c, '(' | ')' | '[' | ']' | ',' | '.' | '+' | '-' | '*' | '/' | '\'' | '|')
            })
        {
            return true;
        }
    }
    // Short arithmetic expression like `a + b`, `n - 1`, `x / 2`
    if trimmed.len() <= 32
        && trimmed
            .chars()
            .any(|c| matches!(c, '+' | '-' | '*' | '/' | '(' | ')'))
        && trimmed.chars().all(|c| {
            c.is_alphanumeric()
                || c.is_whitespace()
                || matches!(c, '+' | '-' | '*' | '/' | '(' | ')' | '[' | ']' | ',' | '.' | '\'')
        })
    {
        return true;
    }
    false
}

/// Convert a LaTeX math expression (without surrounding `$` delimiters) into clean Unicode.
pub(crate) fn convert_latex_expr(expr: &str) -> String {
    let mut s = expr.trim().to_owned();
    if s.is_empty() {
        return s;
    }

    // Remove sizing/delimiter prefixes that carry no Unicode meaning.
    for prefix in [
        r"\left", r"\right", r"\bigl", r"\bigr", r"\Bigl", r"\Bigr", r"\biggl", r"\biggr",
        r"\Biggl", r"\Biggr", r"\big", r"\Big", r"\bigg", r"\Bigg", r"\displaystyle",
        r"\textstyle", r"\scriptstyle",
    ] {
        s = replace_command(&s, prefix, "");
    }

    // Handle \frac{a}{b}, \dfrac{a}{b}, \tfrac{a}{b}
    s = replace_frac(&s);

    // Handle \sqrt[n]{x} and \sqrt{x}
    s = replace_sqrt(&s);

    // Handle \mathbb{X}
    s = replace_mathbb(&s);

    // Handle accent commands: \hat{x}, \bar{x}, \tilde{x}, \vec{x}, \dot{x}, \ddot{x}, \overline{x}
    for (cmd, combining) in [
        (r"\hat", '\u{0302}'),
        (r"\widehat", '\u{0302}'),
        (r"\bar", '\u{0304}'),
        (r"\overline", '\u{0304}'),
        (r"\tilde", '\u{0303}'),
        (r"\widetilde", '\u{0303}'),
        (r"\vec", '\u{20D7}'),
        (r"\dot", '\u{0307}'),
        (r"\ddot", '\u{0308}'),
    ] {
        s = replace_accent(&s, cmd, combining);
    }

    // Unwrap font/text wrapper commands: \text{...}, \mathrm{...}, \mathbf{...}, etc.
    for cmd in [
        r"\text",
        r"\textrm",
        r"\textbf",
        r"\textit",
        r"\mathrm",
        r"\mathbf",
        r"\boldsymbol",
        r"\mathit",
        r"\mathcal",
        r"\mathscr",
        r"\mathsf",
        r"\mathtt",
        r"\mathfrak",
        r"\operatorname",
        r"\mbox",
    ] {
        s = unwrap_braced_command(&s, cmd);
    }

    // Replace LaTeX symbol commands with Unicode equivalents (longest-first safe via boundary check).
    s = replace_latex_symbols(&s);

    // Convert escaped braces / spacing / punctuation
    s = s
        .replace(r"\{", "{")
        .replace(r"\}", "}")
        .replace(r"\|", "‖")
        .replace(r"\,", " ")
        .replace(r"\;", " ")
        .replace(r"\:", " ")
        .replace(r"\!", "")
        .replace(r"\quad", " ")
        .replace(r"\qquad", " ")
        .replace(r"\ ", " ")
        .replace(r"\%", "%");

    // Convert superscripts `^{...}` / `^x` and subscripts `_{...}` / `_x`
    s = convert_scripts(&s);

    // Collapse redundant spaces and tidy around punctuation
    collapse_math_spaces(&s)
}

fn is_ascii_alpha_at(bytes: &[u8], idx: usize) -> bool {
    bytes.get(idx).is_some_and(u8::is_ascii_alphabetic)
}

fn replace_command(input: &str, cmd: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with(cmd) && !is_ascii_alpha_at(bytes, i + cmd.len()) {
            out.push_str(replacement);
            i += cmd.len();
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn read_braced(s: &str, start: usize) -> Option<(String, usize)> {
    let rest = &s[start..];
    let trimmed_offset = rest.len() - rest.trim_start().len();
    let pos = start + trimmed_offset;
    if !s[pos..].starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = pos;
    for (rel, ch) in s[pos..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let inner = &s[pos + 1..pos + rel];
                    return Some((inner.to_owned(), pos + rel + 1));
                }
            }
            _ => {}
        }
        i = pos + rel;
    }
    let _ = i;
    None
}

fn unwrap_braced_command(input: &str, cmd: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with(cmd) && !is_ascii_alpha_at(bytes, i + cmd.len()) {
            if let Some((inner, next)) = read_braced(input, i + cmd.len()) {
                out.push_str(&inner);
                i = next;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn replace_mathbb(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let cmd = r"\mathbb";
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with(cmd) && !is_ascii_alpha_at(bytes, i + cmd.len()) {
            if let Some((inner, next)) = read_braced(input, i + cmd.len()) {
                for ch in inner.chars() {
                    out.push(match ch {
                        'R' => 'ℝ',
                        'N' => 'ℕ',
                        'Z' => 'ℤ',
                        'Q' => 'ℚ',
                        'C' => 'ℂ',
                        'E' => '𝔼',
                        'P' => 'ℙ',
                        'H' => 'ℍ',
                        '1' => '𝟙',
                        other => other,
                    });
                }
                i = next;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn replace_accent(input: &str, cmd: &str, combining: char) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with(cmd) && !is_ascii_alpha_at(bytes, i + cmd.len()) {
            if let Some((inner, next)) = read_braced(input, i + cmd.len()) {
                let inner = inner.trim();
                let mut chars = inner.chars();
                if let Some(first) = chars.next() {
                    out.push(first);
                    out.push(combining);
                    for rest in chars {
                        out.push(rest);
                    }
                }
                i = next;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn needs_parens(s: &str) -> bool {
    let t = s.trim();
    t.contains('+') || t.contains('-') || t.contains(' ')
}

fn replace_frac(input: &str) -> String {
    let mut cur = input.to_owned();
    for _ in 0..4 {
        let mut changed = false;
        let mut out = String::with_capacity(cur.len());
        let bytes = cur.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let matched_cmd = [r"\dfrac", r"\tfrac", r"\frac"]
                .into_iter()
                .find(|cmd| cur[i..].starts_with(cmd) && !is_ascii_alpha_at(bytes, i + cmd.len()));
            if let Some(cmd) = matched_cmd {
                if let Some((num, after_num)) = read_braced(&cur, i + cmd.len()) {
                    if let Some((den, after_den)) = read_braced(&cur, after_num) {
                        let num_s = convert_latex_expr(&num);
                        let den_s = convert_latex_expr(&den);
                        if needs_parens(&num_s) {
                            out.push('(');
                            out.push_str(&num_s);
                            out.push(')');
                        } else {
                            out.push_str(&num_s);
                        }
                        out.push('/');
                        if needs_parens(&den_s) {
                            out.push('(');
                            out.push_str(&den_s);
                            out.push(')');
                        } else {
                            out.push_str(&den_s);
                        }
                        i = after_den;
                        changed = true;
                        continue;
                    }
                }
            }
            let ch = cur[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        cur = out;
        if !changed {
            break;
        }
    }
    cur
}

fn replace_sqrt(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let cmd = r"\sqrt";
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with(cmd) && !is_ascii_alpha_at(bytes, i + cmd.len()) {
            let mut pos = i + cmd.len();
            let mut root_prefix = String::new();
            if input[pos..].starts_with('[') {
                if let Some(close) = input[pos..].find(']') {
                    let deg = input[pos + 1..pos + close].trim();
                    if let Some(sup) = to_superscript_str(deg) {
                        root_prefix = sup;
                    }
                    pos += close + 1;
                }
            }
            if let Some((inner, next)) = read_braced(input, pos) {
                let inner_s = convert_latex_expr(&inner);
                out.push_str(&root_prefix);
                out.push('√');
                if inner_s.chars().count() > 1 {
                    out.push('(');
                    out.push_str(&inner_s);
                    out.push(')');
                } else {
                    out.push_str(&inner_s);
                }
                i = next;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn replace_latex_symbols(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && is_ascii_alpha_at(bytes, i + 1) {
            let mut end = i + 1;
            while is_ascii_alpha_at(bytes, end) {
                end += 1;
            }
            let name = &input[i + 1..end];
            if let Some(sym) = latex_symbol(name) {
                out.push_str(sym);
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn latex_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        // Lowercase Greek
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" | "vartheta" => "θ",
        "iota" => "ι",
        "kappa" | "varkappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" | "varpi" => "π",
        "rho" | "varrho" => "ρ",
        "sigma" | "varsigma" => "σ",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" | "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        // Uppercase Greek
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        // Operators & relations
        "in" => " ∈ ",
        "notin" => " ∉ ",
        "ni" => " ∋ ",
        "le" | "leq" | "leqslant" => " ≤ ",
        "ge" | "geq" | "geqslant" => " ≥ ",
        "ne" | "neq" => " ≠ ",
        "approx" => " ≈ ",
        "equiv" => " ≡ ",
        "sim" => " ∼ ",
        "simeq" => " ≃ ",
        "cong" => " ≅ ",
        "propto" => " ∝ ",
        "ll" => " ≪ ",
        "gg" => " ≫ ",
        "cdot" | "centerdot" => "·",
        "times" => " × ",
        "div" => " ÷ ",
        "pm" => " ± ",
        "mp" => " ∓ ",
        "to" | "rightarrow" => " → ",
        "leftarrow" | "gets" => " ← ",
        "leftrightarrow" => " ↔ ",
        "Rightarrow" | "implies" => " ⇒ ",
        "Leftarrow" => " ⇐ ",
        "Leftrightarrow" | "iff" => " ⇔ ",
        "mapsto" => " ↦ ",
        "infty" => "∞",
        "partial" => "∂",
        "nabla" => "∇",
        "sum" => "∑",
        "prod" => "∏",
        "int" => "∫",
        "iint" => "∬",
        "oint" => "∮",
        "forall" => "∀",
        "exists" => "∃",
        "nexists" => "∄",
        "subset" => " ⊂ ",
        "subseteq" => " ⊆ ",
        "supset" => " ⊃ ",
        "supseteq" => " ⊇ ",
        "cup" | "bigcup" => " ∪ ",
        "cap" | "bigcap" => " ∩ ",
        "setminus" => " ∖ ",
        "emptyset" | "varnothing" => "∅",
        "angle" => "∠",
        "perp" => "⊥",
        "parallel" => "∥",
        "circ" => "∘",
        "degree" => "°",
        "dots" | "ldots" | "cdots" => "…",
        "vdots" => "⋮",
        "ddots" => "⋱",
        "mid" => " | ",
        "land" | "wedge" => " ∧ ",
        "lor" | "vee" => " ∨ ",
        "neg" | "lnot" => "¬",
        "oplus" => " ⊕ ",
        "otimes" => " ⊗ ",
        "star" => "⋆",
        "ast" => "*",
        "dagger" => "†",
        "ell" => "ℓ",
        "hbar" => "ℏ",
        "Re" => "ℜ",
        "Im" => "ℑ",
        "aleph" => "ℵ",
        "max" => "max",
        "min" => "min",
        "arg" => "arg",
        "argmax" => "argmax",
        "argmin" => "argmin",
        "log" => "log",
        "ln" => "ln",
        "exp" => "exp",
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "lim" => "lim",
        "sup" => "sup",
        "inf" => "inf",
        "det" => "det",
        "Pr" => "Pr",
        _ => return None,
    })
}

fn to_subscript_char(ch: char) -> Option<char> {
    Some(match ch {
        '0' => '₀',
        '1' => '₁',
        '2' => '₂',
        '3' => '₃',
        '4' => '₄',
        '5' => '₅',
        '6' => '₆',
        '7' => '₇',
        '8' => '₈',
        '9' => '₉',
        '+' => '₊',
        '-' => '₋',
        '=' => '₌',
        '(' => '₍',
        ')' => '₎',
        'a' => 'ₐ',
        'e' => 'ₑ',
        'h' => 'ₕ',
        'i' => 'ᵢ',
        'j' => 'ⱼ',
        'k' => 'ₖ',
        'l' => 'ₗ',
        'm' => 'ₘ',
        'n' => 'ₙ',
        'o' => 'ₒ',
        'p' => 'ₚ',
        'r' => 'ᵣ',
        's' => 'ₛ',
        't' => 'ₜ',
        'u' => 'ᵤ',
        'v' => 'ᵥ',
        'x' => 'ₓ',
        'β' => 'ᵦ',
        'γ' => 'ᵧ',
        'ρ' => 'ᵨ',
        'φ' => 'ᵩ',
        'χ' => 'ᵪ',
        _ => return None,
    })
}

fn to_superscript_char(ch: char) -> Option<char> {
    Some(match ch {
        '0' => '⁰',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        '4' => '⁴',
        '5' => '⁵',
        '6' => '⁶',
        '7' => '⁷',
        '8' => '⁸',
        '9' => '⁹',
        '+' => '⁺',
        '-' => '⁻',
        '=' => '⁼',
        '(' => '⁽',
        ')' => '⁾',
        'n' => 'ⁿ',
        'i' => 'ⁱ',
        'a' => 'ᵃ',
        'b' => 'ᵇ',
        'c' => 'ᶜ',
        'd' => 'ᵈ',
        'e' => 'ᵉ',
        'f' => 'ᶠ',
        'g' => 'ᵍ',
        'h' => 'ʰ',
        'j' => 'ʲ',
        'k' => 'ᵏ',
        'l' => 'ˡ',
        'm' => 'ᵐ',
        'o' => 'ᵒ',
        'p' => 'ᵖ',
        'r' => 'ʳ',
        's' => 'ˢ',
        't' => 'ᵗ',
        'u' => 'ᵘ',
        'v' => 'ᵛ',
        'w' => 'ʷ',
        'x' => 'ˣ',
        'y' => 'ʸ',
        'z' => 'ᶻ',
        'T' => 'ᵀ',
        'N' => 'ᴺ',
        '∘' => '°',
        '*' => '*',
        _ => return None,
    })
}

fn to_subscript_str(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    s.chars().map(to_subscript_char).collect()
}

fn to_superscript_str(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    s.chars().map(to_superscript_char).collect()
}

fn convert_scripts(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'_' || b == b'^' {
            let is_sub = b == b'_';
            if let Some((inner, next)) = read_braced(input, i + 1) {
                let inner = inner.trim();
                let converted = if is_sub {
                    to_subscript_str(inner)
                } else {
                    to_superscript_str(inner)
                };
                if let Some(u) = converted {
                    out.push_str(&u);
                } else {
                    out.push(if is_sub { '_' } else { '^' });
                    out.push_str(inner);
                }
                i = next;
                continue;
            }
            if let Some(next_ch) = input[i + 1..].chars().next() {
                let converted = if is_sub {
                    to_subscript_char(next_ch)
                } else {
                    to_superscript_char(next_ch)
                };
                if let Some(u) = converted {
                    out.push(u);
                } else {
                    out.push(if is_sub { '_' } else { '^' });
                    out.push(next_ch);
                }
                i += 1 + next_ch.len_utf8();
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collapse_math_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.replace("( ", "(")
        .replace(" )", ")")
        .replace("[ ", "[")
        .replace(" ]", "]")
        .replace(" ,", ",")
        .replace(" · ", "·")
        .replace("· ", "·")
        .replace(" ·", "·")
}

fn is_math_alphanumeric(ch: char) -> bool {
    matches!(ch as u32, 0x1D400..=0x1D7FF | 0x2100..=0x214F)
}

fn is_pua_math_glyph(ch: char) -> bool {
    matches!(ch as u32, 0xE000..=0xF8FF)
}

fn is_greek_math(ch: char) -> bool {
    matches!(ch as u32, 0x0391..=0x03A9 | 0x03B1..=0x03C9 | 0x03D0..=0x03D6)
}

fn is_math_operator(ch: char) -> bool {
    matches!(
        ch,
        '∈' | '∉'
            | '≤'
            | '≥'
            | '≠'
            | '≈'
            | '≡'
            | '±'
            | '∓'
            | '×'
            | '÷'
            | '∑'
            | '∏'
            | '∫'
            | '∂'
            | '∇'
            | '∀'
            | '∃'
            | '⊂'
            | '⊆'
            | '⊃'
            | '⊇'
            | '∪'
            | '∩'
            | '∞'
            | '→'
            | '←'
            | '↔'
            | '⇒'
            | '⇐'
            | '⇔'
            | '√'
            | '−'
            | '∕'
            | '∗'
            | '∝'
            | '∼'
            | '⊥'
            | '∥'
            | '∠'
    )
}

fn is_sub_or_sup_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2070..=0x209F | 0x00B2 | 0x00B3 | 0x00B9 | 0x1D62..=0x1D6A
    )
}

fn is_math_anchor(ch: char) -> bool {
    is_math_alphanumeric(ch)
        || is_pua_math_glyph(ch)
        || is_greek_math(ch)
        || is_math_operator(ch)
}

/// Detect whether a paragraph is purely a standalone formula / equation block
/// (no real prose sentence) and should be kept verbatim without calling the LLM.
pub(crate) fn is_standalone_formula(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let math_chars = trimmed
        .chars()
        .filter(|&c| is_math_anchor(c) || is_sub_or_sup_char(c) || matches!(c, '=' | '<' | '>' | '+' | '^' | '_'))
        .count();
    if math_chars == 0 {
        return false;
    }
    // Count ordinary English prose words (>= 3 ASCII letters, excluding common math function names).
    let prose_words = trimmed
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| {
            w.len() >= 3
                && !matches!(
                    w.to_ascii_lowercase().as_str(),
                    "max" | "min" | "arg" | "argmax" | "argmin" | "sin" | "cos" | "tan" | "log"
                        | "exp" | "lim" | "sup" | "inf" | "det" | "los" | "mod" | "and" | "for"
                        | "where" | "with" | "otherwise"
                )
        })
        .count();
    if prose_words == 0 {
        return math_chars >= 2 || trimmed.contains('=');
    }
    // Allow 1-2 short subscript labels inside an explicit equation (e.g. `𝑧𝑖,threat(𝑡) = max(...)`).
    prose_words <= 2 && trimmed.contains('=') && math_chars >= 4 && !trimmed.ends_with('.')
}

/// Protect inline Unicode mathematical expressions (such as `𝑖`, `𝐶𝑡`, `𝑓𝑖(𝑡) ∈ [0,1]`,
/// `LOS(𝐱𝑡,𝐱𝑞;𝐺𝑡)`, `Δ𝑡`, `𝑡`) with BabelDOC-compatible `[[BD_F_N]]` placeholders before
/// sending prose to the LLM so the model cannot rewrite or corrupt math symbols.
pub(crate) fn protect_math_spans(text: &str) -> (String, Vec<(String, String)>) {
    if !text.chars().any(is_math_anchor) {
        return (text.to_owned(), Vec::new());
    }

    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let n = chars.len();

    // Mark byte ranges of existing [[BD_...]] placeholders and <sN> / </sN> tags as untouchable.
    let mut locked = vec![false; n];
    let mut i = 0;
    while i < n {
        let byte_pos = chars[i].0;
        let rest = &text[byte_pos..];
        if rest.starts_with("[[BD_") {
            if let Some(end_rel) = rest.find("]]") {
                let end_byte = byte_pos + end_rel + 2;
                while i < n && chars[i].0 < end_byte {
                    locked[i] = true;
                    i += 1;
                }
                continue;
            }
        }
        if rest.starts_with("<s") || rest.starts_with("</s") {
            if let Some(gt_rel) = rest.find('>') {
                let tag = &rest[..=gt_rel];
                let inner = tag
                    .trim_start_matches("</s")
                    .trim_start_matches("<s")
                    .trim_end_matches('>');
                if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                    let end_byte = byte_pos + gt_rel + 1;
                    while i < n && chars[i].0 < end_byte {
                        locked[i] = true;
                        i += 1;
                    }
                    continue;
                }
            }
        }
        i += 1;
    }

    let is_token_math_char = |ch: char| -> bool {
        is_math_anchor(ch)
            || is_sub_or_sup_char(ch)
            || ch.is_ascii_digit()
            || matches!(ch, '_' | '^' | '=' | '<' | '>' | '+' | '-' | '*' | '/' | '\'' | '′' | '’' | '.')
    };

    let mut spans: Vec<(usize, usize)> = Vec::new(); // char index ranges [start, end)
    let mut idx = 0;
    while idx < n {
        if locked[idx] || !is_math_anchor(chars[idx].1) {
            idx += 1;
            continue;
        }
        // Skip standalone degree/times/minus without math neighbors (e.g. "2 × 3" or "a − b" handled normally).
        let mut start = idx;
        let mut end = idx + 1;

        // Expand left to capture attached function name like `LOS(` or `max(` or `0.35` before `𝑟𝑖(𝑡)`.
        if start > 0 && !locked[start - 1] && chars[start - 1].1 == '(' {
            let mut fstart = start - 1;
            while fstart > 0 && !locked[fstart - 1] && chars[fstart - 1].1.is_ascii_alphabetic() {
                fstart -= 1;
            }
            if fstart < start - 1 {
                let fname = &text[chars[fstart].0..chars[start - 1].0];
                if fname.len() <= 6
                    && (fname.chars().all(|c| c.is_ascii_uppercase())
                        || matches!(
                            fname.to_ascii_lowercase().as_str(),
                            "max" | "min" | "arg" | "log" | "exp" | "sin" | "cos" | "tan" | "lim" | "pr"
                        ))
                {
                    start = fstart;
                }
            }
        }
        while start > 0
            && !locked[start - 1]
            && (chars[start - 1].1.is_ascii_digit() || chars[start - 1].1 == '.')
        {
            start -= 1;
        }

        // Expand right through math characters, balanced parentheses/brackets, and short subscript words.
        let mut paren_depth: i32 = if start < idx && text[chars[start].0..chars[idx].0].ends_with('(') {
            1
        } else {
            0
        };
        let mut bracket_depth: i32 = 0;
        while end < n && !locked[end] {
            let ch = chars[end].1;
            if is_token_math_char(ch) {
                // Stop before a trailing sentence period or possessive apostrophe like `𝑖’s`.
                if ch == '.' && (end + 1 >= n || !chars[end + 1].1.is_ascii_digit()) {
                    break;
                }
                if matches!(ch, '\'' | '’')
                    && end + 1 < n
                    && chars[end + 1].1.eq_ignore_ascii_case(&'s')
                    && (end + 2 >= n || !chars[end + 2].1.is_alphabetic())
                {
                    break;
                }
                end += 1;
                continue;
            }
            if ch == '(' {
                paren_depth += 1;
                end += 1;
                continue;
            }
            if ch == ')' && paren_depth > 0 {
                paren_depth -= 1;
                end += 1;
                continue;
            }
            if ch == '[' {
                // Only enter `[` if preceded by an operator like `∈ ` or another math char.
                if end > start && !chars[end - 1].1.is_ascii_alphabetic() {
                    bracket_depth += 1;
                    end += 1;
                    continue;
                }
            }
            if ch == ']' && bracket_depth > 0 {
                bracket_depth -= 1;
                end += 1;
                continue;
            }
            // Inside balanced parens/brackets, allow commas, semicolons, spaces, and short ASCII labels.
            if (paren_depth > 0 || bracket_depth > 0)
                && (matches!(ch, ',' | ';' | ' ') || ch.is_ascii_alphabetic())
            {
                end += 1;
                continue;
            }
            // Allow subscript comma+word immediately attached to a math symbol (e.g. `𝑧𝑖,threat(𝑡)`).
            if ch == ','
                && end + 1 < n
                && !locked[end + 1]
                && chars[end + 1].1.is_ascii_lowercase()
            {
                let mut wend = end + 1;
                while wend < n && !locked[wend] && chars[wend].1.is_ascii_lowercase() {
                    wend += 1;
                }
                if wend - (end + 1) <= 8 && wend < n && chars[wend].1 == '(' {
                    end = wend;
                    continue;
                }
            }
            // Allow single space bridging to a math operator or bracketed interval (`𝑓𝑖(𝑡) ∈ [0,1]`).
            if ch == ' ' && end + 1 < n && !locked[end + 1] {
                let next = chars[end + 1].1;
                if is_math_operator(next)
                    || matches!(next, '=' | '<' | '>' | '+' | '−' | '[')
                    || (end > start && is_math_operator(chars[end - 1].1) && (is_math_anchor(next) || next.is_ascii_digit() || next == '['))
                {
                    end += 1;
                    continue;
                }
            }
            break;
        }

        // Trim trailing spaces or unmatched punctuation.
        while end > start && matches!(chars[end - 1].1, ' ' | ',' | ';' | ':' | '.') {
            end -= 1;
        }
        // Only protect if the span still contains a math anchor (not pure ASCII punctuation).
        let span_start_byte = chars[start].0;
        let span_end_byte = if end < n { chars[end].0 } else { text.len() };
        let snippet = &text[span_start_byte..span_end_byte];
        // Avoid protecting lone operators like `−` or `×` that have no variable/symbol attached.
        let has_var_or_multi = snippet.chars().any(|c| {
            is_math_alphanumeric(c) || is_pua_math_glyph(c) || is_greek_math(c)
        }) || snippet.chars().count() >= 3;
        if has_var_or_multi {
            if let Some(prev) = spans.last_mut() {
                if start <= prev.1 {
                    prev.1 = prev.1.max(end);
                    idx = end;
                    continue;
                }
            }
            spans.push((start, end));
        }
        idx = end.max(idx + 1);
    }

    if spans.is_empty() {
        return (text.to_owned(), Vec::new());
    }

    // Build output with unique [[BD_F_N]] placeholders that do not collide with existing text.
    let mut out = String::with_capacity(text.len() + spans.len() * 12);
    let mut mapping = Vec::with_capacity(spans.len());
    let mut next_id = 1usize;
    let mut cursor = 0usize;
    for (s_idx, e_idx) in spans {
        let s_byte = chars[s_idx].0;
        let e_byte = if e_idx < n { chars[e_idx].0 } else { text.len() };
        out.push_str(&text[cursor..s_byte]);
        let mut token = format!("[[BD_F_{next_id}]]");
        while text.contains(&token) {
            next_id += 1;
            token = format!("[[BD_F_{next_id}]]");
        }
        next_id += 1;
        out.push_str(&token);
        mapping.push((token, text[s_byte..e_byte].to_owned()));
        cursor = e_byte;
    }
    out.push_str(&text[cursor..]);
    (out, mapping)
}

/// Restore `[[BD_F_N]]` placeholders back to their exact original Unicode math spans.
/// Returns `None` if the model dropped or altered any placeholder.
pub(crate) fn restore_math_spans(translated: &str, spans: &[(String, String)]) -> Option<String> {
    if spans.is_empty() {
        return Some(translated.to_owned());
    }
    let mut out = translated.to_owned();
    for (token, original) in spans {
        if !out.contains(token.as_str()) {
            return None;
        }
        out = out.replacen(token.as_str(), original, 1);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{
        is_standalone_formula, normalize_math_to_unicode, protect_math_spans, restore_math_spans,
    };

    #[test]
    fn converts_inline_and_display_latex_to_unicode() {
        assert_eq!(
            normalize_math_to_unicode(r"在仿真时间 $ t $，对于行人 $ i $ 来说，工作环境 $ \mathcal{C}_t $。"),
            "在仿真时间 t，对于行人 i 来说，工作环境 Cₜ。"
        );
        assert_eq!(
            normalize_math_to_unicode(r"物理网格中，$R_i$ 表示可视半径，$\varphi_i$ 表示视场角。"),
            "物理网格中，Rᵢ 表示可视半径，φᵢ 表示视场角。"
        );
        assert_eq!(
            normalize_math_to_unicode(r"其中，$ f_i(t) \in [0,1] $ 表示恐惧状态，$ \Delta t $ 为时间步长。"),
            "其中，fᵢ(t) ∈ [0,1] 表示恐惧状态，Δ t 为时间步长。"
        );
        assert_eq!(
            normalize_math_to_unicode(r"距离为 $\frac{d_i(t)}{12}$ 且满足 $x^2 + y^2 \le R_i^2$。"),
            "距离为 dᵢ(t)/12 且满足 x² + y² ≤ Rᵢ²。"
        );
        assert_eq!(
            normalize_math_to_unicode(r"向量空间 $x \in \mathbb{R}^n$ 且 \( \alpha \neq \beta \)。"),
            "向量空间 x ∈ ℝⁿ 且 α ≠ β。"
        );
    }

    #[test]
    fn preserves_currency_and_placeholders() {
        assert_eq!(
            normalize_math_to_unicode("成本从 $100 降到 $50，同时保留 [[BD_F_1]] 与 [[多智能体|Multi-Agent]]。"),
            "成本从 $100 降到 $50，同时保留 [[BD_F_1]] 与 [[多智能体|Multi-Agent]]。"
        );
        assert_eq!(
            normalize_math_to_unicode("<s1>保持原样 $x_0 = 1$。</s1>"),
            "<s1>保持原样 x₀ = 1。</s1>"
        );
    }

    #[test]
    fn protects_and_restores_unicode_math_spans_verbatim() {
        let src = "<s1>where 𝑓𝑖(𝑡) ∈ [0,1] is pedestrian 𝑖’s fear state, Δ𝑡 is the simulation time step, and LOS(𝐱𝑡,𝐱𝑞;𝐺𝑡) tests line of sight.</s1>";
        let (protected, spans) = protect_math_spans(src);
        assert!(protected.contains("[[BD_F_1]]"));
        assert!(protected.contains("<s1>"));
        assert!(protected.contains("</s1>"));
        assert!(!protected.contains("𝑓𝑖(𝑡)"));
        assert!(!protected.contains("LOS(𝐱𝑡,𝐱𝑞;𝐺𝑡)"));
        assert_eq!(
            restore_math_spans(&protected, &spans).as_deref(),
            Some(src)
        );
        // Dropping a placeholder must be caught deterministically.
        assert!(restore_math_spans("译文丢了占位符", &spans).is_none());
    }

    #[test]
    fn detects_standalone_formulas_without_catching_prose() {
        assert!(is_standalone_formula("𝑧𝑖,threat(𝑡) = max(0.55, 1 − 𝑑𝑖(𝑡)∕12)"));
        assert!(!is_standalone_formula(
            "where 𝑑𝑖(𝑡) is the distance in meters from pedestrian 𝑖 to the moving threat."
        ));
        assert!(!is_standalone_formula(
            "Experimental results showed 71.9% movement and 23/66 evacuated."
        ));
    }
}
