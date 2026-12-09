export const SEARCH_SYNTAX_HINT =
  'Search tips: use "quotes" or \'quotes\' for multi-word phrases, AND / OR / NOT (default AND), parentheses ( ), and wildcards * (any characters) or ? (single character). Example: beethoven karajan NOT live';

type PatternAtom =
  | { kind: 'lit'; ch: string }
  | { kind: 'qmark' }
  | { kind: 'star' };

type TermMatcher =
  | { kind: 'plain'; needle: string }
  | { kind: 'wildcard'; pattern: PatternAtom[] };

type Token =
  | { kind: 'term'; matcher: TermMatcher }
  | { kind: 'and'; raw: string }
  | { kind: 'or'; raw: string }
  | { kind: 'not'; raw: string }
  | { kind: 'lparen' }
  | { kind: 'rparen' };

type Expr =
  | { kind: 'term'; matcher: TermMatcher }
  | { kind: 'not'; expr: Expr }
  | { kind: 'and'; left: Expr; right: Expr }
  | { kind: 'or'; left: Expr; right: Expr };

export type CompiledSearchQuery = {
  readonly isEmpty: boolean;
  matchesFields(fields: readonly string[]): boolean;
  matchesLowercasedFields(lowercasedFields: readonly string[]): boolean;
  matchesText(text: string): boolean;
};

const EMPTY_COMPILED_QUERY: CompiledSearchQuery = {
  isEmpty: true,
  matchesFields: () => true,
  matchesLowercasedFields: () => true,
  matchesText: () => true,
};

export function compileSearchQuery(rawQuery: string): CompiledSearchQuery {
  const trimmed = rawQuery.trim();
  if (!trimmed) {
    return EMPTY_COMPILED_QUERY;
  }

  const tokens = tokenize(trimmed);
  if (tokens.length === 0) {
    return EMPTY_COMPILED_QUERY;
  }

  const expr = parseTokens(tokens);
  if (!expr) {
    return EMPTY_COMPILED_QUERY;
  }

  return {
    isEmpty: false,
    matchesFields(fields: readonly string[]): boolean {
      const lowercased = fields.map((field) => field.toLowerCase());
      return evaluateExpr(expr, lowercased);
    },
    matchesLowercasedFields(lowercasedFields: readonly string[]): boolean {
      return evaluateExpr(expr, lowercasedFields);
    },
    matchesText(text: string): boolean {
      return evaluateExpr(expr, [text.toLowerCase()]);
    },
  };
}

export function matchesSearchQuery(
  rawQuery: string,
  fields: readonly string[],
): boolean {
  return compileSearchQuery(rawQuery).matchesFields(fields);
}

function pushLowercasedLiterals(atoms: PatternAtom[], ch: string): void {
  const lowered = ch.toLowerCase();
  if (lowered.length === 1) {
    atoms.push({ kind: 'lit', ch: lowered });
    return;
  }
  for (const unit of Array.from(lowered)) {
    atoms.push({ kind: 'lit', ch: unit });
  }
}

function buildTermMatcher(atoms: PatternAtom[]): TermMatcher {
  let hasWildcard = false;
  for (const atom of atoms) {
    if (atom.kind !== 'lit') {
      hasWildcard = true;
      break;
    }
  }

  if (!hasWildcard) {
    return {
      kind: 'plain',
      needle: atoms.map((atom) => (atom.kind === 'lit' ? atom.ch : '')).join(''),
    };
  }

  // Substring wildcard matching is equivalent to full-string glob matching with
  // implicit leading and trailing '*' wildcards.
  const pattern: PatternAtom[] = [{ kind: 'star' }];
  for (const atom of atoms) {
    if (atom.kind === 'star' && pattern[pattern.length - 1]?.kind === 'star') {
      continue;
    }
    pattern.push(atom);
  }
  if (pattern[pattern.length - 1]?.kind !== 'star') {
    pattern.push({ kind: 'star' });
  }

  return { kind: 'wildcard', pattern };
}

function buildPlainTermMatcher(text: string): TermMatcher {
  return { kind: 'plain', needle: text.toLowerCase() };
}

function isWhitespace(ch: string): boolean {
  return /\s/.test(ch);
}

function tokenize(input: string): Token[] {
  const chars = Array.from(input);
  const tokens: Token[] = [];
  let i = 0;

  while (i < chars.length) {
    const ch = chars[i];

    if (isWhitespace(ch)) {
      i += 1;
      continue;
    }

    if (ch === '(') {
      tokens.push({ kind: 'lparen' });
      i += 1;
      continue;
    }

    if (ch === ')') {
      tokens.push({ kind: 'rparen' });
      i += 1;
      continue;
    }

    if (ch === '"' || ch === "'") {
      const quote = ch;
      i += 1;
      const atoms: PatternAtom[] = [];

      while (i < chars.length) {
        const current = chars[i];
        if (current === quote) {
          i += 1;
          break;
        }
        if (current === '\\' && i + 1 < chars.length) {
          const next = chars[i + 1];
          if (next === quote || next === '*' || next === '?') {
            pushLowercasedLiterals(atoms, next);
            i += 2;
            continue;
          }
        }
        if (current === '*') {
          atoms.push({ kind: 'star' });
          i += 1;
          continue;
        }
        if (current === '?') {
          atoms.push({ kind: 'qmark' });
          i += 1;
          continue;
        }
        pushLowercasedLiterals(atoms, current);
        i += 1;
      }

      if (atoms.length > 0) {
        tokens.push({ kind: 'term', matcher: buildTermMatcher(atoms) });
      }
      continue;
    }

    const atoms: PatternAtom[] = [];
    let rawWord = '';
    let hasWildcard = false;
    let hasEscape = false;

    while (i < chars.length) {
      const current = chars[i];
      if (isWhitespace(current) || current === '(' || current === ')' || current === '"') {
        break;
      }
      if (current === '\\' && i + 1 < chars.length) {
        const next = chars[i + 1];
        if (next === '*' || next === '?') {
          hasEscape = true;
          pushLowercasedLiterals(atoms, next);
          i += 2;
          continue;
        }
      }
      if (current === '*') {
        hasWildcard = true;
        atoms.push({ kind: 'star' });
        i += 1;
        continue;
      }
      if (current === '?') {
        hasWildcard = true;
        atoms.push({ kind: 'qmark' });
        i += 1;
        continue;
      }
      pushLowercasedLiterals(atoms, current);
      rawWord += current;
      i += 1;
    }

    if (!hasWildcard && !hasEscape) {
      const upper = rawWord.toUpperCase();
      if (upper === 'AND') {
        tokens.push({ kind: 'and', raw: rawWord.toLowerCase() });
        continue;
      }
      if (upper === 'OR') {
        tokens.push({ kind: 'or', raw: rawWord.toLowerCase() });
        continue;
      }
      if (upper === 'NOT') {
        tokens.push({ kind: 'not', raw: rawWord.toLowerCase() });
        continue;
      }
    }

    if (atoms.length > 0) {
      tokens.push({ kind: 'term', matcher: buildTermMatcher(atoms) });
    }
  }

  return tokens;
}

function parseTokens(tokens: Token[]): Expr | null {
  // When the user has typed only a single keyword (e.g., mid-typing "andras",
  // "orpheus", or "notturno"), treat it as a literal search term.
  if (tokens.length === 1) {
    const only = tokens[0];
    if (only.kind === 'and' || only.kind === 'or' || only.kind === 'not') {
      return { kind: 'term', matcher: buildPlainTermMatcher(only.raw) };
    }
  }

  let pos = 0;

  function peek(): Token | undefined {
    return tokens[pos];
  }

  function parseOrExpr(inParens: boolean): Expr | null {
    let left: Expr | null = null;

    while (pos < tokens.length) {
      const tok = peek();
      if (!tok) {
        break;
      }
      if (tok.kind === 'rparen') {
        if (inParens) {
          break;
        }
        pos += 1;
        continue;
      }
      if (tok.kind === 'or') {
        pos += 1;
        continue;
      }
      const beforePos = pos;
      left = parseAndExpr(inParens);
      if (left || pos === beforePos) {
        break;
      }
    }

    while (pos < tokens.length) {
      const tok = peek();
      if (!tok) {
        break;
      }
      if (tok.kind === 'rparen') {
        if (inParens) {
          break;
        }
        pos += 1;
        continue;
      }

      if (tok.kind === 'or') {
        while (peek()?.kind === 'or') {
          pos += 1;
        }
        const beforePos = pos;
        const right = parseAndExpr(inParens);
        if (right) {
          left = left ? { kind: 'or', left, right } : right;
        } else if (pos === beforePos) {
          break;
        }
        continue;
      }

      const beforePos = pos;
      const right = parseAndExpr(inParens);
      if (right) {
        left = left ? { kind: 'and', left, right } : right;
      } else if (pos === beforePos) {
        break;
      }
    }

    return left;
  }

  function parseAndExpr(inParens: boolean): Expr | null {
    while (pos < tokens.length) {
      const tok = peek();
      if (!tok) {
        break;
      }
      if (tok.kind === 'and') {
        pos += 1;
        continue;
      }
      if (tok.kind === 'rparen' && !inParens) {
        pos += 1;
        continue;
      }
      break;
    }

    let left = parseNotExpr(inParens);

    while (pos < tokens.length) {
      const tok = peek();
      if (!tok) {
        break;
      }
      if (tok.kind === 'or') {
        break;
      }
      if (tok.kind === 'rparen') {
        if (inParens) {
          break;
        }
        pos += 1;
        continue;
      }
      if (tok.kind === 'and') {
        while (peek()?.kind === 'and') {
          pos += 1;
        }
        const afterAnd = peek();
        if (!afterAnd || afterAnd.kind === 'or' || (inParens && afterAnd.kind === 'rparen')) {
          break;
        }
      }

      const beforePos = pos;
      const right = parseNotExpr(inParens);
      if (right) {
        left = left ? { kind: 'and', left, right } : right;
      } else if (pos === beforePos) {
        break;
      }
    }

    return left;
  }

  function parseNotExpr(inParens: boolean): Expr | null {
    if (peek()?.kind === 'not') {
      pos += 1;
      const operand = parseNotExpr(inParens);
      return operand ? { kind: 'not', expr: operand } : null;
    }
    return parsePrimary(inParens);
  }

  function parsePrimary(inParens: boolean): Expr | null {
    while (!inParens && peek()?.kind === 'rparen') {
      pos += 1;
    }

    const tok = peek();
    if (!tok) {
      return null;
    }

    if (tok.kind === 'term') {
      pos += 1;
      return { kind: 'term', matcher: tok.matcher };
    }

    if (tok.kind === 'lparen') {
      pos += 1;
      const inner = parseOrExpr(true);
      if (peek()?.kind === 'rparen') {
        pos += 1;
      }
      return inner;
    }

    return null;
  }

  return parseOrExpr(false);
}

function evaluateExpr(expr: Expr, lowercasedFields: readonly string[]): boolean {
  switch (expr.kind) {
    case 'term':
      return matchTermAcrossFields(expr.matcher, lowercasedFields);
    case 'not':
      return !evaluateExpr(expr.expr, lowercasedFields);
    case 'and':
      return (
        evaluateExpr(expr.left, lowercasedFields) &&
        evaluateExpr(expr.right, lowercasedFields)
      );
    case 'or':
      return (
        evaluateExpr(expr.left, lowercasedFields) ||
        evaluateExpr(expr.right, lowercasedFields)
      );
  }
}

function matchTermAcrossFields(
  matcher: TermMatcher,
  lowercasedFields: readonly string[],
): boolean {
  if (matcher.kind === 'plain') {
    for (let i = 0; i < lowercasedFields.length; i += 1) {
      if (lowercasedFields[i].includes(matcher.needle)) {
        return true;
      }
    }
    return false;
  }

  for (let i = 0; i < lowercasedFields.length; i += 1) {
    if (matchWildcardPattern(matcher.pattern, lowercasedFields[i])) {
      return true;
    }
  }
  return false;
}

function matchWildcardPattern(pattern: PatternAtom[], text: string): boolean {
  const textChars = Array.from(text);
  let ti = 0;
  let pi = 0;
  let starPi = -1;
  let starTi = 0;

  while (ti < textChars.length) {
    const atom = pattern[pi];
    if (atom && atom.kind === 'star') {
      starPi = pi;
      starTi = ti;
      pi += 1;
    } else if (
      atom &&
      (atom.kind === 'qmark' || (atom.kind === 'lit' && atom.ch === textChars[ti]))
    ) {
      pi += 1;
      ti += 1;
    } else if (starPi !== -1) {
      pi = starPi + 1;
      starTi += 1;
      ti = starTi;
    } else {
      return false;
    }
  }

  while (pi < pattern.length && pattern[pi].kind === 'star') {
    pi += 1;
  }

  return pi === pattern.length;
}
