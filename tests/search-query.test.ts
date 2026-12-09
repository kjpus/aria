import assert from 'node:assert/strict';
import test from 'node:test';
import {
  compileSearchQuery,
  matchesSearchQuery,
} from '../src/lib/search-query.ts';

const BEETHOVEN_KARAJAN = [
  'Symphony No. 5 in C minor, Op. 67',
  'Ludwig van Beethoven',
  'Herbert von Karajan / Berliner Philharmoniker',
  '1963',
];

const BEETHOVEN_ABBADO = [
  'Symphony No. 9 in D minor, Op. 125',
  'Ludwig van Beethoven',
  'Claudio Abbado / Wiener Philharmoniker',
  '1987',
];

const MOZART_BOHM = [
  'Symphony No. 40 in G minor, K. 550',
  'Wolfgang Amadeus Mozart',
  'Karl Böhm / Berliner Philharmoniker',
  '1962',
];

const BACH_GOULD = [
  'Goldberg Variations, BWV 988',
  'Johann Sebastian Bach',
  'Glenn Gould',
  '1981',
];

test('default implicit AND matches across separate fields', () => {
  assert.equal(matchesSearchQuery('beethoven karajan', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('beethoven karajan', BEETHOVEN_ABBADO), false);
  assert.equal(matchesSearchQuery('beethoven karajan', MOZART_BOHM), false);
  assert.equal(matchesSearchQuery('beethoven 1963', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('beethoven 1987', BEETHOVEN_KARAJAN), false);
});

test('single and double quotes mark multi-word terms', () => {
  assert.equal(matchesSearchQuery('"symphony no. 5" karajan', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('"symphony no. 9" karajan', BEETHOVEN_KARAJAN), false);
  assert.equal(matchesSearchQuery("'berliner philharmoniker' beethoven", BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery("'wiener philharmoniker' beethoven", BEETHOVEN_ABBADO), true);
  assert.equal(matchesSearchQuery("'wiener philharmoniker' beethoven", BEETHOVEN_KARAJAN), false);

  // Quoted multi-word phrase must not span across separate fields
  assert.equal(matchesSearchQuery('"beethoven herbert"', BEETHOVEN_KARAJAN), false);
  assert.equal(matchesSearchQuery("'beethoven karajan'", BEETHOVEN_KARAJAN), false);

  // Unclosed quotes remain usable while live typing
  assert.equal(matchesSearchQuery('"symphony no. 5', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery("'herbert von", BEETHOVEN_KARAJAN), true);
});

test('apostrophes inside unquoted words stay literal', () => {
  const fields = ["L'Orfeo", 'Claudio Monteverdi', "Viola d'amore"];
  assert.equal(matchesSearchQuery("l'orfeo monteverdi", fields), true);
  assert.equal(matchesSearchQuery("d'amore", fields), true);
  assert.equal(matchesSearchQuery("l'orfeo bach", fields), false);
});

test('boolean operators AND, OR, NOT and precedence', () => {
  const explicitAnd = compileSearchQuery('beethoven AND karajan');
  assert.equal(explicitAnd.matchesFields(BEETHOVEN_KARAJAN), true);
  assert.equal(explicitAnd.matchesFields(BEETHOVEN_ABBADO), false);

  const orQuery = compileSearchQuery('bach OR mozart');
  assert.equal(orQuery.matchesFields(BACH_GOULD), true);
  assert.equal(orQuery.matchesFields(MOZART_BOHM), true);
  assert.equal(orQuery.matchesFields(BEETHOVEN_KARAJAN), false);

  // AND binds tighter than OR: (beethoven AND karajan) OR (mozart AND bohm)
  const precedenceQuery = compileSearchQuery('beethoven karajan OR mozart böhm');
  assert.equal(precedenceQuery.matchesFields(BEETHOVEN_KARAJAN), true);
  assert.equal(precedenceQuery.matchesFields(BEETHOVEN_ABBADO), false);
  assert.equal(precedenceQuery.matchesFields(MOZART_BOHM), true);

  // NOT with implicit AND, explicit AND, and unary prefix
  const notQuery = compileSearchQuery('beethoven NOT karajan');
  assert.equal(notQuery.matchesFields(BEETHOVEN_KARAJAN), false);
  assert.equal(notQuery.matchesFields(BEETHOVEN_ABBADO), true);
  assert.equal(notQuery.matchesFields(MOZART_BOHM), false);

  const andNotQuery = compileSearchQuery('beethoven AND NOT karajan');
  assert.equal(andNotQuery.matchesFields(BEETHOVEN_KARAJAN), false);
  assert.equal(andNotQuery.matchesFields(BEETHOVEN_ABBADO), true);

  const prefixNot = compileSearchQuery('NOT karajan');
  assert.equal(prefixNot.matchesFields(BEETHOVEN_KARAJAN), false);
  assert.equal(prefixNot.matchesFields(BEETHOVEN_ABBADO), true);
  assert.equal(prefixNot.matchesFields(BACH_GOULD), true);

  // Double negation
  const doubleNot = compileSearchQuery('NOT NOT karajan');
  assert.equal(doubleNot.matchesFields(BEETHOVEN_KARAJAN), true);
  assert.equal(doubleNot.matchesFields(BEETHOVEN_ABBADO), false);

  // Parentheses grouping
  const grouped = compileSearchQuery('(beethoven OR mozart) NOT karajan');
  assert.equal(grouped.matchesFields(BEETHOVEN_KARAJAN), false);
  assert.equal(grouped.matchesFields(BEETHOVEN_ABBADO), true);
  assert.equal(grouped.matchesFields(MOZART_BOHM), true);
  assert.equal(grouped.matchesFields(BACH_GOULD), false);

  const negatedGroup = compileSearchQuery('NOT (karajan OR abbado)');
  assert.equal(negatedGroup.matchesFields(BEETHOVEN_KARAJAN), false);
  assert.equal(negatedGroup.matchesFields(BEETHOVEN_ABBADO), false);
  assert.equal(negatedGroup.matchesFields(BACH_GOULD), true);

  // Case-insensitive operators
  assert.equal(matchesSearchQuery('beethoven and not karajan', BEETHOVEN_ABBADO), true);
  assert.equal(matchesSearchQuery('beethoven and not karajan', BEETHOVEN_KARAJAN), false);
  assert.equal(matchesSearchQuery('bach or mozart', MOZART_BOHM), true);

  // Quoted operators are literal terms
  const romeo = ['Romeo and Juliet', 'Sergei Prokofiev'];
  assert.equal(matchesSearchQuery('"and" prokofiev', romeo), true);
  assert.equal(matchesSearchQuery("'or' prokofiev", romeo), false);
});

test('wildcards ? (single char) and * (arbitrary chars)', () => {
  assert.equal(matchesSearchQuery('beeth?ven', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('beeth??ven', BEETHOVEN_KARAJAN), false);
  assert.equal(matchesSearchQuery('beeth?ven', ['Beethven']), false);

  assert.equal(matchesSearchQuery('tchaik*sky', ['Pyotr Ilyich Tchaikovsky']), true);
  assert.equal(matchesSearchQuery('tchaik*sky', ['Pyotr Tchaikowsky']), true);
  assert.equal(matchesSearchQuery('tchaik*sky', ['Ludwig van Beethoven']), false);

  assert.equal(matchesSearchQuery('symph*no.?5', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('symph*no.?9', BEETHOVEN_KARAJAN), false);
  assert.equal(matchesSearchQuery('"symphony no. ?"', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('"symphony no. ?"', BEETHOVEN_ABBADO), true);
  assert.equal(matchesSearchQuery("'goldberg * bwv 9??'", BACH_GOULD), true);
  assert.equal(matchesSearchQuery('196?', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('196?', BEETHOVEN_ABBADO), false);

  // Wildcards do not bridge across separate fields
  assert.equal(matchesSearchQuery('beethoven*1963', BEETHOVEN_KARAJAN), false);

  // Escaped wildcards match literally; normal backslashes (Windows paths) stay literal
  assert.equal(matchesSearchQuery('"who\\?"', ['Who?']), true);
  assert.equal(matchesSearchQuery('"who\\?"', ['Whoa']), false);
  assert.equal(matchesSearchQuery('"a\\*b"', ['a*b']), true);
  assert.equal(matchesSearchQuery('"a\\*b"', ['axxxb']), false);
  assert.equal(
    matchesSearchQuery('D:\\Music\\Beethoven', ['D:\\Music\\Beethoven\\01.flac']),
    true,
  );
  assert.equal(
    matchesSearchQuery('"D:\\Music\\Beethoven"', ['D:\\Music\\Beethoven\\01.flac']),
    true,
  );
});

test('live-typing partial queries and malformed inputs degrade gracefully', () => {
  assert.equal(compileSearchQuery('').isEmpty, true);
  assert.equal(compileSearchQuery('   ').isEmpty, true);
  assert.equal(compileSearchQuery('""').isEmpty, true);
  assert.equal(compileSearchQuery('()').isEmpty, true);

  // Single keyword treated as literal term while user is typing words like Andras / Notturno / Orpheus
  assert.equal(matchesSearchQuery('and', ['András Schiff']), true);
  assert.equal(matchesSearchQuery('not', ['Notturno']), true);
  assert.equal(matchesSearchQuery('or', ['Orpheus']), true);

  // Trailing incomplete operators preserve left-hand expression
  assert.equal(matchesSearchQuery('beethoven AND', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('beethoven OR', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('beethoven NOT', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('beethoven AND NOT', BEETHOVEN_KARAJAN), true);

  // Stray or unclosed parentheses do not crash or drop terms
  assert.equal(matchesSearchQuery('(beethoven OR mozart', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('beethoven ) karajan', BEETHOVEN_KARAJAN), true);
  assert.equal(matchesSearchQuery('() beethoven ()', BEETHOVEN_KARAJAN), true);
});

test('pathological wildcard patterns run in linear time without backtracking blowup', () => {
  const longText = 'a'.repeat(5000);
  const start = performance.now();
  const matched = matchesSearchQuery('*a*a*a*a*a*a*a*a*a*a*a*b', [longText]);
  const elapsedMs = performance.now() - start;
  assert.equal(matched, false);
  assert.ok(elapsedMs < 200, `expected fast wildcard evaluation, took ${elapsedMs}ms`);
});
