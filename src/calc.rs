//! Pure-memory math expression evaluator for the Spotlight command palette.
//! Zero I/O, zero allocations beyond the formatted result string, bounded recursion.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    Number(f64),
    Ident(&'static str),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
}

const MAX_INPUT_CHARS: usize = 128;
const MAX_PARSE_DEPTH: usize = 32;

/// Evaluate a math expression into a clean display string, or `None` if the query
/// is not an explicit computation (for example, a bare number like `"123"`).
pub fn evaluate(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_INPUT_CHARS {
        return None;
    }
    let normalized = normalize_expr(trimmed);
    let expr = normalized.trim_end_matches('=').trim();
    if expr.is_empty() {
        return None;
    }
    let (tokens, has_computation) = tokenize(expr)?;
    if tokens.is_empty() || !has_computation {
        return None;
    }
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        depth: 0,
        used_op: false,
    };
    let value = parser.parse_expr()?;
    if parser.pos != tokens.len() || !parser.used_op || !value.is_finite() {
        return None;
    }
    Some(format_result(value))
}

fn normalize_expr(input: &str) -> String {
    input
        .chars()
        .map(|ch| match ch {
            '×' | '＊' => '*',
            '÷' | '／' => '/',
            '（' => '(',
            '）' => ')',
            '＋' => '+',
            '－' | '−' => '-',
            '％' => '%',
            '＾' => '^',
            '＝' => '=',
            '．' => '.',
            _ => ch,
        })
        .collect()
}

fn tokenize(expr: &str) -> Option<(Vec<Token>, bool)> {
    let bytes = expr.as_bytes();
    let mut i = 0usize;
    let mut tokens = Vec::new();
    let mut has_computation = false;

    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            b'+' => {
                tokens.push(Token::Plus);
                has_computation = true;
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                has_computation = true;
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                has_computation = true;
                i += 1;
            }
            b'/' => {
                tokens.push(Token::Slash);
                has_computation = true;
                i += 1;
            }
            b'%' => {
                tokens.push(Token::Percent);
                has_computation = true;
                i += 1;
            }
            b'^' => {
                tokens.push(Token::Caret);
                has_computation = true;
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                has_computation = true;
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                let mut seen_dot = false;
                let mut seen_digit = false;
                while i < bytes.len() {
                    let b = bytes[i];
                    if b.is_ascii_digit() {
                        seen_digit = true;
                        i += 1;
                    } else if b == b'.' && !seen_dot {
                        seen_dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                if !seen_digit {
                    return None;
                }
                let num: f64 = expr[start..i].parse().ok()?;
                if !num.is_finite() {
                    return None;
                }
                tokens.push(Token::Number(num));
            }
            b'a'..=b'z' | b'A'..=b'Z' => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let ident = match expr[start..i].to_ascii_lowercase().as_str() {
                    "pi" => "pi",
                    "e" => "e",
                    "sqrt" => "sqrt",
                    "abs" => "abs",
                    "sin" => "sin",
                    "cos" => "cos",
                    "tan" => "tan",
                    "ln" => "ln",
                    "log" => "log",
                    "round" => "round",
                    "floor" => "floor",
                    "ceil" => "ceil",
                    _ => return None,
                };
                if !matches!(ident, "pi" | "e") {
                    has_computation = true;
                }
                tokens.push(Token::Ident(ident));
            }
            _ => return None,
        }
    }

    Some((tokens, has_computation))
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
    used_op: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.pos).copied()
    }

    fn peek_next(&self) -> Option<Token> {
        self.tokens.get(self.pos + 1).copied()
    }

    fn starts_primary(token: Token) -> bool {
        matches!(
            token,
            Token::Number(_) | Token::Ident(_) | Token::LParen
        )
    }

    fn enter(&mut self) -> Option<()> {
        self.depth += 1;
        (self.depth <= MAX_PARSE_DEPTH).then_some(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_expr(&mut self) -> Option<f64> {
        self.enter()?;
        let mut lhs = self.parse_term()?;
        while let Some(op) = self.peek() {
            match op {
                Token::Plus => {
                    self.pos += 1;
                    self.used_op = true;
                    lhs += self.parse_term()?;
                }
                Token::Minus => {
                    self.pos += 1;
                    self.used_op = true;
                    lhs -= self.parse_term()?;
                }
                _ => break,
            }
        }
        self.leave();
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f64> {
        self.enter()?;
        let mut lhs = self.parse_power()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Star => {
                    self.pos += 1;
                    self.used_op = true;
                    lhs *= self.parse_power()?;
                }
                Token::Slash => {
                    self.pos += 1;
                    self.used_op = true;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        self.leave();
                        return None;
                    }
                    lhs /= rhs;
                }
                Token::Percent
                    if self
                        .peek_next()
                        .is_some_and(|next| Self::starts_primary(next) || matches!(next, Token::Plus | Token::Minus)) =>
                {
                    self.pos += 1;
                    self.used_op = true;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        self.leave();
                        return None;
                    }
                    lhs %= rhs;
                }
                _ if Self::starts_primary(tok) => {
                    self.used_op = true;
                    lhs *= self.parse_power()?;
                }
                _ => break,
            }
        }
        self.leave();
        Some(lhs)
    }

    fn parse_power(&mut self) -> Option<f64> {
        self.enter()?;
        let base = self.parse_unary()?;
        let value = if matches!(self.peek(), Some(Token::Caret)) {
            self.pos += 1;
            self.used_op = true;
            let exp = self.parse_power()?;
            base.powf(exp)
        } else {
            base
        };
        self.leave();
        Some(value)
    }

    fn parse_unary(&mut self) -> Option<f64> {
        self.enter()?;
        let value = match self.peek() {
            Some(Token::Plus) => {
                self.pos += 1;
                self.used_op = true;
                self.parse_unary()?
            }
            Some(Token::Minus) => {
                self.pos += 1;
                self.used_op = true;
                -self.parse_unary()?
            }
            _ => self.parse_postfix()?,
        };
        self.leave();
        Some(value)
    }

    fn parse_postfix(&mut self) -> Option<f64> {
        let mut value = self.parse_primary()?;
        while matches!(self.peek(), Some(Token::Percent))
            && !self
                .peek_next()
                .is_some_and(|next| Self::starts_primary(next) || matches!(next, Token::Plus | Token::Minus))
        {
            self.pos += 1;
            self.used_op = true;
            value /= 100.0;
        }
        Some(value)
    }

    fn parse_primary(&mut self) -> Option<f64> {
        match self.peek()? {
            Token::Number(n) => {
                self.pos += 1;
                Some(n)
            }
            Token::Ident("pi") => {
                self.pos += 1;
                Some(std::f64::consts::PI)
            }
            Token::Ident("e") => {
                self.pos += 1;
                Some(std::f64::consts::E)
            }
            Token::Ident(name) => {
                self.pos += 1;
                if !matches!(self.peek(), Some(Token::LParen)) {
                    return None;
                }
                self.pos += 1;
                let arg = self.parse_expr()?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return None;
                }
                self.pos += 1;
                self.used_op = true;
                match name {
                    "sqrt" => {
                        if arg >= 0.0 {
                            Some(arg.sqrt())
                        } else {
                            None
                        }
                    }
                    "abs" => Some(arg.abs()),
                    "sin" => Some(arg.sin()),
                    "cos" => Some(arg.cos()),
                    "tan" => Some(arg.tan()),
                    "ln" => {
                        if arg > 0.0 {
                            Some(arg.ln())
                        } else {
                            None
                        }
                    }
                    "log" => {
                        if arg > 0.0 {
                            Some(arg.log10())
                        } else {
                            None
                        }
                    }
                    "round" => Some(arg.round()),
                    "floor" => Some(arg.floor()),
                    "ceil" => Some(arg.ceil()),
                    _ => None,
                }
            }
            Token::LParen => {
                self.pos += 1;
                let inner = self.parse_expr()?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return None;
                }
                self.pos += 1;
                self.used_op = true;
                Some(inner)
            }
            _ => None,
        }
    }
}

fn format_result(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    if value.abs() < 1e15 && (value - value.round()).abs() < 1e-12 {
        return format!("{}", value.round() as i64);
    }
    if value.abs() >= 1e15 || (value != 0.0 && value.abs() < 1e-9) {
        return format!("{value:.10e}");
    }
    let rounded = format!("{value:.12}");
    let trimmed = rounded.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::evaluate;

    #[test]
    fn evaluates_basic_precedence_and_float_cleanup() {
        assert_eq!(evaluate("128 * 1.13").as_deref(), Some("144.64"));
        assert_eq!(evaluate("0.1 + 0.2").as_deref(), Some("0.3"));
        assert_eq!(evaluate("2 + 3 * 4").as_deref(), Some("14"));
        assert_eq!(evaluate("2^3^2").as_deref(), Some("512"));
        assert_eq!(evaluate("2(3 + 4)").as_deref(), Some("14"));
        assert_eq!(evaluate("(2+3)(4+5)").as_deref(), Some("45"));
    }

    #[test]
    fn evaluates_percent_modulo_chinese_symbols_and_functions() {
        assert_eq!(evaluate("200 * 15%").as_deref(), Some("30"));
        assert_eq!(evaluate("10 % 3").as_deref(), Some("1"));
        assert_eq!(evaluate("（12＋8）×3＝").as_deref(), Some("60"));
        assert_eq!(evaluate("sqrt(81) + abs(-5)").as_deref(), Some("14"));
        assert_eq!(evaluate("log(1000)").as_deref(), Some("3"));
        assert_eq!(evaluate("2pi").as_deref(), Some("6.28318530718"));
    }

    #[test]
    fn rejects_bare_numbers_errors_and_excessive_nesting() {
        assert_eq!(evaluate(""), None);
        assert_eq!(evaluate("123"), None);
        assert_eq!(evaluate("360"), None);
        assert_eq!(evaluate("pi"), None);
        assert_eq!(evaluate("10 / 0"), None);
        assert_eq!(evaluate("10 % 0"), None);
        assert_eq!(evaluate("sqrt(-1)"), None);
        assert_eq!(evaluate("chrome"), None);
        let deep = format!("{}1{}", "(".repeat(40), ")".repeat(40));
        assert_eq!(evaluate(&deep), None);
    }
}
