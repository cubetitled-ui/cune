//! Conservative, idempotent indentation formatter for `.cn` source files.
//! Preserves comments, string literals, and interpolated strings verbatim.

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Code,
    BlockComment,
}

/// Format a `.cn` source string with 4-space indentation and normalized blank lines.
pub fn format_source(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    let mut indent: usize = 0;
    let mut state = State::Code;
    let mut in_str = false;
    let mut interp_stack: Vec<(usize, usize)> = Vec::new(); // (brace_depth, paren_bracket_depth)
    let mut prev_blank = false;

    for raw_line in src.split('\n') {
        let raw_no_cr = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = raw_no_cr.trim();
        if state == State::Code && !in_str && trimmed.is_empty() {
            if !out.is_empty() && !prev_blank {
                out.push('\n');
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;

        // If inside a multiline string continuation, preserve verbatim (including CRLF).
        if in_str {
            out.push_str(raw_line);
            out.push('\n');
            scan_line(raw_no_cr, &mut state, &mut in_str, &mut interp_stack, &mut indent);
            continue;
        }

        if state == State::BlockComment {
            if trimmed.is_empty() {
                out.push('\n');
            } else if trimmed.starts_with("*/") {
                let trailing_closes = trimmed[2..]
                    .trim_start()
                    .chars()
                    .take_while(|c| matches!(c, '}' | ')' | ']'))
                    .count();
                let line_indent = indent.saturating_sub(trailing_closes);
                out.push_str(&"    ".repeat(line_indent));
                if trailing_closes == 0 {
                    out.push(' ');
                }
                out.push_str(trimmed);
                out.push('\n');
            } else {
                let lead = "    ".repeat(indent);
                out.push_str(&lead);
                if trimmed.starts_with('*') {
                    out.push(' ');
                }
                out.push_str(trimmed);
                out.push('\n');
            }
            scan_line(trimmed, &mut state, &mut in_str, &mut interp_stack, &mut indent);
            continue;
        }

        // Count leading closing delimiters, stopping if a `}` closes a string interpolation.
        let mut leading_closes = 0usize;
        let mut sim_interp = interp_stack.clone();
        for c in trimmed.chars() {
            match c {
                '}' => {
                    if let Some((bd, _)) = sim_interp.last_mut() {
                        if *bd == 0 {
                            leading_closes += 1;
                            sim_interp.pop();
                            break;
                        }
                        *bd -= 1;
                    }
                    leading_closes += 1;
                }
                ')' | ']' => {
                    if let Some((_, pd)) = sim_interp.last_mut() {
                        if *pd > 0 {
                            *pd -= 1;
                        }
                    }
                    leading_closes += 1;
                }
                _ => break,
            }
        }
        let line_indent = indent.saturating_sub(leading_closes);
        for _ in 0..line_indent {
            out.push_str("    ");
        }
        out.push_str(trimmed);
        out.push('\n');

        let mut next_indent = indent;
        scan_line(trimmed, &mut state, &mut in_str, &mut interp_stack, &mut next_indent);
        indent = next_indent;
    }

    // Trim trailing extra blank lines to exactly one trailing newline.
    while out.ends_with("\n\n") {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn scan_line(
    line: &str,
    state: &mut State,
    in_str: &mut bool,
    interp_stack: &mut Vec<(usize, usize)>,
    indent: &mut usize,
) {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();

        if *state == State::BlockComment {
            if ch == '*' && next == Some('/') {
                *state = State::Code;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if *in_str {
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == '"' {
                *in_str = false;
                i += 1;
                continue;
            }
            if ch == '{' {
                interp_stack.push((0, 0));
                *indent += 1;
                *in_str = false;
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }

        if ch == '/' && next == Some('/') {
            break;
        }
        if ch == '/' && next == Some('*') {
            *state = State::BlockComment;
            i += 2;
            continue;
        }
        if ch == '"' {
            *in_str = true;
            i += 1;
            continue;
        }
        if ch == '{' {
            if let Some((bd, _)) = interp_stack.last_mut() {
                *bd += 1;
            }
            *indent += 1;
            i += 1;
            continue;
        }
        if ch == '}' {
            if let Some((bd, _)) = interp_stack.last_mut() {
                if *bd == 0 {
                    interp_stack.pop();
                    *indent = indent.saturating_sub(1);
                    *in_str = true;
                    i += 1;
                    continue;
                }
                *bd -= 1;
            }
            *indent = indent.saturating_sub(1);
            i += 1;
            continue;
        }
        if matches!(ch, '(' | '[') {
            if let Some((_, pd)) = interp_stack.last_mut() {
                *pd += 1;
            }
            *indent += 1;
        } else if matches!(ch, ')' | ']') {
            if let Some((_, pd)) = interp_stack.last_mut() {
                *pd = pd.saturating_sub(1);
            }
            *indent = indent.saturating_sub(1);
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::format_source;

    #[test]
    fn indents_blocks_and_is_idempotent() {
        let messy = r#"
fun main() {
let x = 1;
if x > 0 {
print("hello {x}");
} else {
print("no");
}


let items = [
1,
2,
];
}
"#;
        let expected = "\
fun main() {
    let x = 1;
    if x > 0 {
        print(\"hello {x}\");
    } else {
        print(\"no\");
    }

    let items = [
        1,
        2,
    ];
}
";
        let got = format_source(messy);
        assert_eq!(got, expected);
        assert_eq!(format_source(&got), got, "formatter must be idempotent");
    }

    #[test]
    fn preserves_comments_and_interp_strings() {
        let src = "\
// header
/* block
 * comment
 */
fun main() {
    let s = \"a {1 + 2} } b\";
    print(s); // {not a block}
}
";
        let got = format_source(src);
        assert_eq!(got, src);
    }

    #[test]
    fn handles_multiline_interp_closer_and_blank_comment_line() {
        let src = "\
fun main() {
    /* line 1

     * line 2
     */
    let s = \"a {
        1 + 2
    } b\";
    print(s);
}
";
        let got = format_source(src);
        assert_eq!(got, src);
        assert_eq!(format_source(&got), got);
    }
}
