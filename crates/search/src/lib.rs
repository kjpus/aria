#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub id: String,
    pub title: String,
    pub kind: String,
}

#[derive(Debug, Default, Clone)]
pub struct SearchService;

impl SearchService {
    pub fn query(&self, _query: &SearchQuery) -> Vec<SearchHit> {
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternAtom {
    Lit(char),
    QMark,
    Star,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TermMatcher {
    Plain(String),
    Wildcard(Vec<PatternAtom>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Term(TermMatcher),
    And(String),
    Or(String),
    Not(String),
    LParen,
    RParen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    Term(TermMatcher),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

/// A compiled search query supporting:
/// - Single- and double-quoted multi-word phrases
/// - Boolean operators `AND`, `OR`, `NOT` (case-insensitive, default `AND`) and parentheses
/// - Simple wildcards `?` (single character) and `*` (zero or more arbitrary characters)
#[derive(Debug, Clone)]
pub struct CompiledSearchQuery {
    expr: Option<Expr>,
}

impl CompiledSearchQuery {
    pub fn parse(raw_query: &str) -> Self {
        let trimmed = raw_query.trim();
        if trimmed.is_empty() {
            return Self { expr: None };
        }
        let tokens = tokenize(trimmed);
        if tokens.is_empty() {
            return Self { expr: None };
        }
        Self {
            expr: parse_tokens(&tokens),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.expr.is_none()
    }

    pub fn matches_fields(&self, fields: &[&str]) -> bool {
        let Some(expr) = &self.expr else {
            return true;
        };
        let lowered: Vec<String> = fields.iter().map(|field| field.to_lowercase()).collect();
        evaluate_expr(expr, &lowered)
    }

    pub fn matches_lowercased_fields(&self, lowercased_fields: &[String]) -> bool {
        let Some(expr) = &self.expr else {
            return true;
        };
        evaluate_expr(expr, lowercased_fields)
    }

    pub fn matches_text(&self, text: &str) -> bool {
        self.matches_fields(&[text])
    }
}

pub fn compile_search_query(raw_query: &str) -> CompiledSearchQuery {
    CompiledSearchQuery::parse(raw_query)
}

pub fn matches_search_query(raw_query: &str, fields: &[&str]) -> bool {
    CompiledSearchQuery::parse(raw_query).matches_fields(fields)
}

fn push_lowercased_literals(atoms: &mut Vec<PatternAtom>, ch: char) {
    for lowered in ch.to_lowercase() {
        atoms.push(PatternAtom::Lit(lowered));
    }
}

fn build_term_matcher(atoms: Vec<PatternAtom>) -> TermMatcher {
    let has_wildcard = atoms
        .iter()
        .any(|atom| matches!(atom, PatternAtom::QMark | PatternAtom::Star));

    if !has_wildcard {
        let needle: String = atoms
            .into_iter()
            .filter_map(|atom| match atom {
                PatternAtom::Lit(ch) => Some(ch),
                _ => None,
            })
            .collect();
        return TermMatcher::Plain(needle);
    }

    // Substring wildcard matching is equivalent to full-string glob matching
    // with implicit leading and trailing '*' wildcards.
    let mut pattern = Vec::with_capacity(atoms.len() + 2);
    pattern.push(PatternAtom::Star);
    for atom in atoms {
        if matches!(atom, PatternAtom::Star) && matches!(pattern.last(), Some(PatternAtom::Star)) {
            continue;
        }
        pattern.push(atom);
    }
    if !matches!(pattern.last(), Some(PatternAtom::Star)) {
        pattern.push(PatternAtom::Star);
    }

    TermMatcher::Wildcard(pattern)
}

fn tokenize(input: &str) -> Vec<Token> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];

        if ch.is_whitespace() {
            i += 1;
            continue;
        }

        if ch == '(' {
            tokens.push(Token::LParen);
            i += 1;
            continue;
        }

        if ch == ')' {
            tokens.push(Token::RParen);
            i += 1;
            continue;
        }

        if ch == '"' || ch == '\'' {
            let quote = ch;
            i += 1;
            let mut atoms = Vec::new();

            while i < chars.len() {
                let current = chars[i];
                if current == quote {
                    i += 1;
                    break;
                }
                if current == '\\' && i + 1 < chars.len() {
                    let next = chars[i + 1];
                    if next == quote || next == '*' || next == '?' {
                        push_lowercased_literals(&mut atoms, next);
                        i += 2;
                        continue;
                    }
                }
                if current == '*' {
                    atoms.push(PatternAtom::Star);
                    i += 1;
                    continue;
                }
                if current == '?' {
                    atoms.push(PatternAtom::QMark);
                    i += 1;
                    continue;
                }
                push_lowercased_literals(&mut atoms, current);
                i += 1;
            }

            if !atoms.is_empty() {
                tokens.push(Token::Term(build_term_matcher(atoms)));
            }
            continue;
        }

        let mut atoms = Vec::new();
        let mut raw_word = String::new();
        let mut has_wildcard = false;
        let mut has_escape = false;

        while i < chars.len() {
            let current = chars[i];
            if current.is_whitespace() || current == '(' || current == ')' || current == '"' {
                break;
            }
            if current == '\\' && i + 1 < chars.len() {
                let next = chars[i + 1];
                if next == '*' || next == '?' {
                    has_escape = true;
                    push_lowercased_literals(&mut atoms, next);
                    i += 2;
                    continue;
                }
            }
            if current == '*' {
                has_wildcard = true;
                atoms.push(PatternAtom::Star);
                i += 1;
                continue;
            }
            if current == '?' {
                has_wildcard = true;
                atoms.push(PatternAtom::QMark);
                i += 1;
                continue;
            }
            push_lowercased_literals(&mut atoms, current);
            raw_word.push(current);
            i += 1;
        }

        if !has_wildcard && !has_escape {
            match raw_word.to_ascii_uppercase().as_str() {
                "AND" => {
                    tokens.push(Token::And(raw_word.to_lowercase()));
                    continue;
                }
                "OR" => {
                    tokens.push(Token::Or(raw_word.to_lowercase()));
                    continue;
                }
                "NOT" => {
                    tokens.push(Token::Not(raw_word.to_lowercase()));
                    continue;
                }
                _ => {}
            }
        }

        if !atoms.is_empty() {
            tokens.push(Token::Term(build_term_matcher(atoms)));
        }
    }

    tokens
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn parse_or_expr(&mut self, in_parens: bool) -> Option<Expr> {
        let mut left: Option<Expr> = None;

        while self.pos < self.tokens.len() {
            match self.peek() {
                None => break,
                Some(Token::RParen) => {
                    if in_parens {
                        break;
                    }
                    self.pos += 1;
                }
                Some(Token::Or(_)) => {
                    self.pos += 1;
                }
                _ => {
                    let before_pos = self.pos;
                    left = self.parse_and_expr(in_parens);
                    if left.is_some() || self.pos == before_pos {
                        break;
                    }
                }
            }
        }

        while self.pos < self.tokens.len() {
            match self.peek() {
                None => break,
                Some(Token::RParen) => {
                    if in_parens {
                        break;
                    }
                    self.pos += 1;
                }
                Some(Token::Or(_)) => {
                    while matches!(self.peek(), Some(Token::Or(_))) {
                        self.pos += 1;
                    }
                    let before_pos = self.pos;
                    if let Some(right) = self.parse_and_expr(in_parens) {
                        left = Some(match left {
                            Some(lhs) => Expr::Or(Box::new(lhs), Box::new(right)),
                            None => right,
                        });
                    } else if self.pos == before_pos {
                        break;
                    }
                }
                _ => {
                    let before_pos = self.pos;
                    if let Some(right) = self.parse_and_expr(in_parens) {
                        left = Some(match left {
                            Some(lhs) => Expr::And(Box::new(lhs), Box::new(right)),
                            None => right,
                        });
                    } else if self.pos == before_pos {
                        break;
                    }
                }
            }
        }

        left
    }

    fn parse_and_expr(&mut self, in_parens: bool) -> Option<Expr> {
        while self.pos < self.tokens.len() {
            match self.peek() {
                Some(Token::And(_)) => self.pos += 1,
                Some(Token::RParen) if !in_parens => self.pos += 1,
                _ => break,
            }
        }

        let mut left = self.parse_not_expr(in_parens);

        while self.pos < self.tokens.len() {
            match self.peek() {
                None | Some(Token::Or(_)) => break,
                Some(Token::RParen) => {
                    if in_parens {
                        break;
                    }
                    self.pos += 1;
                    continue;
                }
                Some(Token::And(_)) => {
                    while matches!(self.peek(), Some(Token::And(_))) {
                        self.pos += 1;
                    }
                    match self.peek() {
                        None | Some(Token::Or(_)) => break,
                        Some(Token::RParen) if in_parens => break,
                        _ => {}
                    }
                }
                _ => {}
            }

            let before_pos = self.pos;
            if let Some(right) = self.parse_not_expr(in_parens) {
                left = Some(match left {
                    Some(lhs) => Expr::And(Box::new(lhs), Box::new(right)),
                    None => right,
                });
            } else if self.pos == before_pos {
                break;
            }
        }

        left
    }

    fn parse_not_expr(&mut self, in_parens: bool) -> Option<Expr> {
        if matches!(self.peek(), Some(Token::Not(_))) {
            self.pos += 1;
            let operand = self.parse_not_expr(in_parens)?;
            return Some(Expr::Not(Box::new(operand)));
        }
        self.parse_primary(in_parens)
    }

    fn parse_primary(&mut self, in_parens: bool) -> Option<Expr> {
        while !in_parens && matches!(self.peek(), Some(Token::RParen)) {
            self.pos += 1;
        }

        match self.peek() {
            Some(Token::Term(matcher)) => {
                self.pos += 1;
                Some(Expr::Term(matcher.clone()))
            }
            Some(Token::LParen) => {
                self.pos += 1;
                let inner = self.parse_or_expr(true);
                if matches!(self.peek(), Some(Token::RParen)) {
                    self.pos += 1;
                }
                inner
            }
            _ => None,
        }
    }
}

fn parse_tokens(tokens: &[Token]) -> Option<Expr> {
    if tokens.len() == 1 {
        match &tokens[0] {
            Token::And(raw) | Token::Or(raw) | Token::Not(raw) => {
                return Some(Expr::Term(TermMatcher::Plain(raw.clone())));
            }
            _ => {}
        }
    }

    let mut parser = Parser { tokens, pos: 0 };
    parser.parse_or_expr(false)
}

fn evaluate_expr(expr: &Expr, lowercased_fields: &[String]) -> bool {
    match expr {
        Expr::Term(matcher) => match_term_across_fields(matcher, lowercased_fields),
        Expr::Not(inner) => !evaluate_expr(inner, lowercased_fields),
        Expr::And(left, right) => {
            evaluate_expr(left, lowercased_fields) && evaluate_expr(right, lowercased_fields)
        }
        Expr::Or(left, right) => {
            evaluate_expr(left, lowercased_fields) || evaluate_expr(right, lowercased_fields)
        }
    }
}

fn match_term_across_fields(matcher: &TermMatcher, lowercased_fields: &[String]) -> bool {
    match matcher {
        TermMatcher::Plain(needle) => lowercased_fields
            .iter()
            .any(|field| field.contains(needle.as_str())),
        TermMatcher::Wildcard(pattern) => lowercased_fields
            .iter()
            .any(|field| match_wildcard_pattern(pattern, field)),
    }
}

fn match_wildcard_pattern(pattern: &[PatternAtom], text: &str) -> bool {
    let text_chars: Vec<char> = text.chars().collect();
    let mut ti = 0usize;
    let mut pi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < text_chars.len() {
        match pattern.get(pi) {
            Some(PatternAtom::Star) => {
                star_pi = Some(pi);
                star_ti = ti;
                pi += 1;
            }
            Some(PatternAtom::QMark) => {
                pi += 1;
                ti += 1;
            }
            Some(PatternAtom::Lit(ch)) if *ch == text_chars[ti] => {
                pi += 1;
                ti += 1;
            }
            _ => {
                if let Some(sp) = star_pi {
                    pi = sp + 1;
                    star_ti += 1;
                    ti = star_ti;
                } else {
                    return false;
                }
            }
        }
    }

    while matches!(pattern.get(pi), Some(PatternAtom::Star)) {
        pi += 1;
    }

    pi == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implicit_and_across_fields() {
        let fields = [
            "Symphony No. 5 in C minor, Op. 67",
            "Ludwig van Beethoven",
            "Herbert von Karajan / Berliner Philharmoniker",
            "1963",
        ];
        assert!(matches_search_query("beethoven karajan", &fields));
        assert!(matches_search_query("beethoven AND karajan", &fields));
        assert!(!matches_search_query("beethoven abbado", &fields));
    }

    #[test]
    fn quoted_multi_word_terms_single_and_double() {
        let fields = [
            "Symphony No. 9 in D minor",
            "Ludwig van Beethoven",
            "Herbert von Karajan / Berliner Philharmoniker",
        ];
        assert!(matches_search_query("\"symphony no. 9\" karajan", &fields));
        assert!(matches_search_query("'berlin philharmonic' OR 'berliner philharmoniker'", &fields));
        assert!(!matches_search_query("\"beethoven karajan\"", &fields));
        // Unclosed quote gracefully works while typing
        assert!(matches_search_query("\"symphony no. 9", &fields));
        assert!(matches_search_query("'herbert von", &fields));
    }

    #[test]
    fn apostrophes_inside_words_stay_literal() {
        let fields = ["L'Orfeo", "Claudio Monteverdi", "Viola d'amore"];
        assert!(matches_search_query("l'orfeo monteverdi", &fields));
        assert!(matches_search_query("d'amore", &fields));
    }

    #[test]
    fn boolean_operators_and_precedence() {
        let beethoven_karajan = ["Symphony No. 5", "Ludwig van Beethoven", "Herbert von Karajan"];
        let beethoven_abbado = ["Symphony No. 5", "Ludwig van Beethoven", "Claudio Abbado"];
        let mozart_bohm = ["Symphony No. 40", "Wolfgang Amadeus Mozart", "Karl Böhm"];

        let q_or = compile_search_query("beethoven karajan OR mozart böhm");
        assert!(q_or.matches_fields(&beethoven_karajan));
        assert!(!q_or.matches_fields(&beethoven_abbado));
        assert!(q_or.matches_fields(&mozart_bohm));

        let q_not = compile_search_query("beethoven NOT karajan");
        assert!(!q_not.matches_fields(&beethoven_karajan));
        assert!(q_not.matches_fields(&beethoven_abbado));
        assert!(!q_not.matches_fields(&mozart_bohm));

        let q_and_not = compile_search_query("beethoven AND NOT karajan");
        assert!(!q_and_not.matches_fields(&beethoven_karajan));
        assert!(q_and_not.matches_fields(&beethoven_abbado));

        let q_prefix_not = compile_search_query("NOT karajan");
        assert!(!q_prefix_not.matches_fields(&beethoven_karajan));
        assert!(q_prefix_not.matches_fields(&beethoven_abbado));

        let q_parens = compile_search_query("(beethoven OR mozart) NOT karajan");
        assert!(!q_parens.matches_fields(&beethoven_karajan));
        assert!(q_parens.matches_fields(&beethoven_abbado));
        assert!(q_parens.matches_fields(&mozart_bohm));

        // Case-insensitive operators
        let q_lower = compile_search_query("beethoven and not karajan");
        assert!(!q_lower.matches_fields(&beethoven_karajan));
        assert!(q_lower.matches_fields(&beethoven_abbado));

        // Quoted operator words are treated literally
        let fields_with_and = ["Romeo and Juliet", "Sergei Prokofiev"];
        assert!(matches_search_query("\"and\" prokofiev", &fields_with_and));
        assert!(!matches_search_query("\"and\" beethoven", &fields_with_and));
    }

    #[test]
    fn wildcards_question_mark_and_asterisk() {
        let fields = [
            "Symphony No. 5 in C minor, Op. 67",
            "Pyotr Ilyich Tchaikovsky",
            "Ludwig van Beethoven",
            "BWV 1007",
            "1963",
        ];

        assert!(matches_search_query("beeth?ven", &fields));
        assert!(!matches_search_query("beeth??ven", &fields));
        assert!(matches_search_query("tchaik*sky", &fields));
        assert!(matches_search_query("tchaik*sky", &["Pyotr Tchaikowsky"]));
        assert!(matches_search_query("symph*no.?5", &fields));
        assert!(matches_search_query("\"symphony no. ?\"", &fields));
        assert!(matches_search_query("bwv 100?", &fields));
        assert!(!matches_search_query("bwv 100?", &["BWV 100"]));
        assert!(matches_search_query("196?", &fields));
        assert!(!matches_search_query("197?", &fields));

        // Wildcards do not bridge across separate fields
        assert!(!matches_search_query("beethoven*bwv", &fields));

        // Escaped literal wildcards
        assert!(matches_search_query("\"who\\?\"", &["Who?"]));
        assert!(!matches_search_query("\"who\\?\"", &["Whoa"]));
    }

    #[test]
    fn live_typing_partial_operator_resilience() {
        let fields = ["András Schiff", "Notturno", "Orpheus", "Ludwig van Beethoven"];
        // Lone keywords match literally while typing
        assert!(matches_search_query("and", &fields));
        assert!(matches_search_query("not", &fields));
        assert!(matches_search_query("or", &fields));
        // Trailing incomplete operators preserve left-hand expression
        assert!(matches_search_query("beethoven AND", &fields));
        assert!(matches_search_query("beethoven OR", &fields));
        assert!(matches_search_query("beethoven NOT", &fields));
        // Empty / whitespace queries match everything
        assert!(compile_search_query("   ").is_empty());
        assert!(matches_search_query("", &fields));
    }
}
