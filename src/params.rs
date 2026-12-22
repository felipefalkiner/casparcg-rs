//! Leitura dos parâmetros de comandos AMCP.

/// Divide uma linha AMCP em tokens: aspas agrupam, `\` escapa e parênteses mantêm o conteúdo junto.
pub fn tokenize(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut depth, mut escaped) = (false, 0i32, false);
    for c in line.chars() {
        if escaped {
            match c {
                '\\' | '"' => current.push(c),
                'n' => current.push('\n'),
                _ => {}
            }
            escaped = false;
            continue;
        }
        match c {
            '\\' => {
                escaped = true;
                continue;
            }
            ' ' if !quoted && depth == 0 => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
                continue;
            }
            '(' if !quoted => depth += 1,
            ')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    current.push(c);
                    tokens.push(std::mem::take(&mut current));
                    continue;
                }
            }
            '"' => {
                quoted = !quoted;
                if depth == 0 {
                    if !quoted {
                        tokens.push(std::mem::take(&mut current));
                    }
                    continue;
                }
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

pub fn has(params: &[String], name: &str) -> bool {
    params.iter().any(|p| p.eq_ignore_ascii_case(name))
}

/// Valor que vem logo depois de `name`.
pub fn get<'a>(params: &'a [String], name: &str) -> Option<&'a str> {
    let i = params.iter().position(|p| p.eq_ignore_ascii_case(name))?;
    params.get(i + 1).map(String::as_str)
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_escapes_and_parens() {
        assert_eq!(
            tokenize(r#"CG 1-20 ADD 1 "lower third/nome" 1 "{\"f0\":\"João \\ \\n\"}""#),
            ["CG", "1-20", "ADD", "1", "lower third/nome", "1", r#"{"f0":"João \ \n"}"#]
        );
        assert_eq!(tokenize(r#"CG 1 UPDATE 1 "a\nb""#)[4], "a\nb");
        assert_eq!(tokenize(r#"PLAY 1-1 "" X"#), ["PLAY", "1-1", "", "X"]);
        assert_eq!(tokenize("PLAY 1-1 A STING (MASK=\"m x\")")[4], "(MASK=\"m x\")");
        assert!(tokenize("  ").is_empty());
    }

    #[test]
    fn lookup() {
        let p = tokenize("AMB LOOP SEEK 10");
        assert!(has(&p, "loop"));
        assert_eq!(get(&p, "seek"), Some("10"));
        assert_eq!(get(&p, "LENGTH"), None);
    }
}
