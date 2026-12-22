//! A tokenizer for GitHub Actions expressions, sufficient to split a condition into its top-level
//! `||` and `&&` terms and to render a term with normalised whitespace. It does not evaluate.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Token {
    /// An identifier, property path, keyword or number.
    Word(String),
    /// A string literal's value, with `''` unescaped.
    Text(String),
    Operator(&'static str),
    Open,
    Close,
    OpenIndex,
    CloseIndex,
    Comma,
}

const OPERATORS: &[&str] = &["||", "&&", "==", "!=", "<=", ">=", "<", ">", "!"];

/// Tokenizes a condition, removing one `${{ }}` wrapper. Returns `None` for text that is not an
/// expression this tokenizer understands.
pub(crate) fn tokenize(condition: &str) -> Option<Vec<Token>> {
    let condition = condition.trim();
    let condition = condition
        .strip_prefix("${{")
        .and_then(|condition| condition.strip_suffix("}}"))
        .unwrap_or(condition);
    let mut tokens = Vec::new();
    let mut rest = condition;
    while let Some(character) = rest.chars().next() {
        if character.is_whitespace() {
            rest = &rest[character.len_utf8()..];
        } else if character == '\'' {
            let mut text = String::new();
            let mut chars = rest[1..].char_indices();
            rest = loop {
                match chars.next()? {
                    (index, '\'') if rest[2 + index..].starts_with('\'') => {
                        text.push('\'');
                        chars.next();
                    }
                    (index, '\'') => break &rest[2 + index..],
                    (_, character) => text.push(character),
                }
            };
            tokens.push(Token::Text(text));
        } else if let Some(token) = match character {
            '(' => Some(Token::Open),
            ')' => Some(Token::Close),
            '[' => Some(Token::OpenIndex),
            ']' => Some(Token::CloseIndex),
            ',' => Some(Token::Comma),
            _ => None,
        } {
            tokens.push(token);
            rest = &rest[1..];
        } else if let Some(operator) = OPERATORS
            .iter()
            .find(|operator| rest.starts_with(**operator))
        {
            tokens.push(Token::Operator(operator));
            rest = &rest[operator.len()..];
        } else {
            let end = rest
                .find(|character: char| {
                    !(character.is_ascii_alphanumeric() || "_-.*+".contains(character))
                })
                .unwrap_or(rest.len());
            if end == 0 {
                return None;
            }
            tokens.push(Token::Word(rest[..end].to_owned()));
            rest = &rest[end..];
        }
    }
    balanced(&tokens).then_some(tokens)
}

fn balanced(tokens: &[Token]) -> bool {
    let mut stack = Vec::new();
    for token in tokens {
        match token {
            Token::Open | Token::OpenIndex => stack.push(token),
            Token::Close if stack.pop() != Some(&Token::Open) => return false,
            Token::CloseIndex if stack.pop() != Some(&Token::OpenIndex) => return false,
            _ => {}
        }
    }
    stack.is_empty()
}

/// Removes parentheses that enclose the whole term.
pub(crate) fn strip(mut tokens: &[Token]) -> &[Token] {
    while let [Token::Open, inner @ .., Token::Close] = tokens
        && balanced(inner)
    {
        tokens = inner;
    }
    tokens
}

/// Splits a term at the given operator outside parentheses, brackets and strings, removing
/// enclosing parentheses from each part.
pub(crate) fn split<'a>(tokens: &'a [Token], operator: &str) -> Vec<&'a [Token]> {
    let tokens = strip(tokens);
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Open | Token::OpenIndex => depth += 1,
            Token::Close | Token::CloseIndex => depth = depth.saturating_sub(1),
            Token::Operator(found) if depth == 0 && *found == operator => {
                parts.push(strip(&tokens[start..index]));
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(strip(&tokens[start..]));
    parts
}

/// The terms of a condition read as a conjunction. `&&` binds tighter than `||`, so a condition
/// with a top-level `||` is a single term.
pub(crate) fn conjuncts(tokens: &[Token]) -> Vec<&[Token]> {
    let disjuncts = split(tokens, "||");
    if disjuncts.len() > 1 {
        vec![strip(tokens)]
    } else {
        split(tokens, "&&")
    }
}

/// Whether a term compares the named property with the string literal, in either order. GitHub
/// compares property names and strings without regard to case.
pub(crate) fn compares(tokens: &[Token], property: &str, operator: &str, value: &str) -> bool {
    let matches = |left: &Token, right: &Token| {
        matches!(left, Token::Word(word) if word.eq_ignore_ascii_case(property))
            && matches!(right, Token::Text(text) if text.eq_ignore_ascii_case(value))
    };
    match strip(tokens) {
        [left, Token::Operator(found), right] if *found == operator => {
            matches(left, right) || matches(right, left)
        }
        _ => false,
    }
}

/// Whether the condition calls one of the named functions.
pub(crate) fn calls(tokens: &[Token], functions: &[&str]) -> bool {
    tokens.windows(2).any(|pair| {
        matches!(pair, [Token::Word(word), Token::Open]
            if functions.iter().any(|function| word.eq_ignore_ascii_case(function)))
    })
}

/// Renders tokens with normalised whitespace.
pub(crate) fn render(tokens: &[Token]) -> String {
    let mut text = String::new();
    let mut previous: Option<&Token> = None;
    for token in tokens {
        let joined = matches!(
            (previous, token),
            (None, _)
                | (
                    Some(Token::Open | Token::OpenIndex | Token::Operator("!")),
                    _
                )
                | (Some(_), Token::Close | Token::CloseIndex | Token::Comma)
                | (Some(Token::Word(_)), Token::Open)
                | (
                    Some(Token::Word(_) | Token::Close | Token::CloseIndex),
                    Token::OpenIndex
                )
        );
        if !joined {
            text.push(' ');
        }
        match token {
            Token::Word(word) => text.push_str(word),
            Token::Text(value) => {
                text.push('\'');
                text.push_str(&value.replace('\'', "''"));
                text.push('\'');
            }
            Token::Operator(operator) => text.push_str(operator),
            Token::Open => text.push('('),
            Token::Close => text.push(')'),
            Token::OpenIndex => text.push('['),
            Token::CloseIndex => text.push(']'),
            Token::Comma => text.push(','),
        }
        previous = Some(token);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_split_at_top_level_operators_only() {
        let tokens = tokenize("${{ (a == 'x || y') && (b || c) && f(d, '(it''s)') }}").unwrap();
        let terms = conjuncts(&tokens);
        assert_eq!(
            terms.iter().map(|term| render(term)).collect::<Vec<_>>(),
            ["a == 'x || y'", "b || c", "f(d, '(it''s)')"]
        );
        let tokens = tokenize("((a || b)) && c || d").unwrap();
        assert_eq!(conjuncts(&tokens).len(), 1);
        assert_eq!(
            split(&tokens, "||")
                .iter()
                .map(|term| render(term))
                .collect::<Vec<_>>(),
            ["((a || b)) && c", "d"]
        );
        assert_eq!(
            render(strip(&tokenize("(a) && (b)").unwrap())),
            "(a) && (b)"
        );
        assert_eq!(
            render(&tokenize("!(a)&&x['y'] !='z'").unwrap()),
            "!(a) && x['y'] != 'z'"
        );
        assert!(calls(&tokenize("always ()").unwrap(), &["always"]));
        for invalid in ["'open", "(a", "a)", "a ~ b", "${{ a }} && b"] {
            assert_eq!(tokenize(invalid), None, "{invalid}");
        }
    }
}
