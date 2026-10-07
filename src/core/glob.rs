//! Tiny case-insensitive glob matcher for "Select by Pattern".
//!
//! Supports `*` (any run, including empty), `?` (exactly one char) and
//! `[abc]` / `[a-z]` / `[!abc]` character classes. Multiple patterns are
//! separated by `;`. Pure and GTK-free so it is unit-testable.

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Star,
    Any,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

/// A compiled single glob pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct Glob {
    tokens: Vec<Token>,
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

impl Glob {
    pub fn new(pattern: &str) -> Glob {
        let chars: Vec<char> = pattern.chars().map(lower).collect();
        let mut tokens = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '*' => {
                    // Collapse runs of `*`; they are equivalent to one.
                    if tokens.last() != Some(&Token::Star) {
                        tokens.push(Token::Star);
                    }
                    i += 1;
                }
                '?' => {
                    tokens.push(Token::Any);
                    i += 1;
                }
                '[' => match parse_class(&chars, i) {
                    Some((token, next)) => {
                        tokens.push(token);
                        i = next;
                    }
                    // Unterminated `[`: treat it as a literal bracket.
                    None => {
                        tokens.push(Token::Literal('['));
                        i += 1;
                    }
                },
                c => {
                    tokens.push(Token::Literal(c));
                    i += 1;
                }
            }
        }
        Glob { tokens }
    }

    /// Whole-string, case-insensitive match.
    pub fn is_match(&self, text: &str) -> bool {
        let text: Vec<char> = text.chars().map(lower).collect();
        let tokens = &self.tokens;
        let (mut t, mut p) = (0usize, 0usize);
        // Position to resume from after the last `*` (token index, text index).
        let mut backtrack: Option<(usize, usize)> = None;
        while t < text.len() {
            match tokens.get(p) {
                Some(Token::Star) => {
                    backtrack = Some((p + 1, t));
                    p += 1;
                    continue;
                }
                Some(tok) if token_matches(tok, text[t]) => {
                    t += 1;
                    p += 1;
                    continue;
                }
                _ => {}
            }
            match backtrack {
                Some((bp, bt)) => {
                    p = bp;
                    t = bt + 1;
                    backtrack = Some((bp, bt + 1));
                }
                None => return false,
            }
        }
        tokens[p..].iter().all(|t| *t == Token::Star)
    }
}

fn token_matches(token: &Token, c: char) -> bool {
    match token {
        Token::Star => true,
        Token::Any => true,
        Token::Literal(l) => *l == c,
        Token::Class { negated, ranges } => {
            ranges.iter().any(|(lo, hi)| *lo <= c && c <= *hi) != *negated
        }
    }
}

/// Parses a class starting at `chars[start] == '['`. Returns the token and
/// the index just past the closing `]`, or `None` if it is unterminated.
fn parse_class(chars: &[char], start: usize) -> Option<(Token, usize)> {
    let mut i = start + 1;
    let negated = matches!(chars.get(i), Some('!') | Some('^'));
    if negated {
        i += 1;
    }
    let mut ranges = Vec::new();
    let first = i;
    while i < chars.len() {
        // A `]` right after the opening is a literal member, as in POSIX.
        if chars[i] == ']' && i > first {
            return Some((Token::Class { negated, ranges }, i + 1));
        }
        let lo = chars[i];
        if chars.get(i + 1) == Some(&'-') && chars.get(i + 2).is_some_and(|c| *c != ']') {
            let hi = chars[i + 2];
            ranges.push((lo.min(hi), lo.max(hi)));
            i += 3;
        } else {
            ranges.push((lo, lo));
            i += 1;
        }
    }
    None
}

/// Splits `input` on `;` and compiles each non-empty piece.
pub fn parse_patterns(input: &str) -> Vec<Glob> {
    input
        .split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(Glob::new)
        .collect()
}

pub fn matches_any(globs: &[Glob], name: &str) -> bool {
    globs.iter().any(|g| g.is_match(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, text: &str) -> bool {
        Glob::new(pattern).is_match(text)
    }

    #[test]
    fn star_matches_any_run() {
        assert!(m("*.jpg", "photo.jpg"));
        assert!(m("*.jpg", ".jpg"));
        assert!(!m("*.jpg", "photo.png"));
        assert!(m("*", ""));
        assert!(m("a*b*c", "aXXbYYc"));
        assert!(!m("a*b*c", "aXXbYY"));
        assert!(m("**.txt", "x.txt"));
    }

    #[test]
    fn question_mark_matches_exactly_one() {
        assert!(m("IMG_????.*", "IMG_0001.jpg"));
        assert!(!m("IMG_????.*", "IMG_001.jpg"));
        assert!(!m("?", ""));
        assert!(m("?", "é"));
    }

    #[test]
    fn matching_is_case_insensitive() {
        assert!(m("*.JPG", "photo.jpg"));
        assert!(m("readme*", "README.md"));
        assert!(m("ŻÓŁW*", "żółw.txt"));
    }

    #[test]
    fn literal_must_match_whole_name() {
        assert!(m("a.txt", "A.TXT"));
        assert!(!m("a.txt", "ba.txt"));
        assert!(!m("a.txt", "a.txt.bak"));
    }

    #[test]
    fn classes_and_ranges() {
        assert!(m("file[123].txt", "file2.txt"));
        assert!(!m("file[123].txt", "file4.txt"));
        assert!(m("[a-c]*", "banana"));
        assert!(!m("[a-c]*", "dog"));
        assert!(m("[!0-9]*", "abc"));
        assert!(!m("[!0-9]*", "1abc"));
        assert!(m("[^x]y", "ay"));
    }

    #[test]
    fn unterminated_class_is_literal() {
        assert!(m("a[b", "a[b"));
        assert!(!m("a[b", "ab"));
    }

    #[test]
    fn backtracking_handles_repeated_prefixes() {
        assert!(m("*aab", "aaaab"));
        assert!(!m("*aab", "aaaba"));
        assert!(m("*a*a*a", "banana"));
    }

    #[test]
    fn multiple_patterns_split_on_semicolon() {
        let globs = parse_patterns("*.jpg; *.png ;;IMG_????.*");
        assert_eq!(globs.len(), 3);
        assert!(matches_any(&globs, "a.PNG"));
        assert!(matches_any(&globs, "IMG_1234.raw"));
        assert!(!matches_any(&globs, "notes.txt"));
    }

    #[test]
    fn empty_input_matches_nothing() {
        assert!(parse_patterns("  ; ").is_empty());
        assert!(!matches_any(&[], "a"));
    }
}
