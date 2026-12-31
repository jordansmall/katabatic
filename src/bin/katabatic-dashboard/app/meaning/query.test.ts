import assert from 'node:assert/strict';
import { test } from 'node:test';
import { differsOnlyInOpenChild, parseQuery, rawQuery } from './query.ts';

test('with drops every segment of a name, keeps the rest as received, and appends the new one', () => {
  const cases: [string, string, string | null, string][] = [
    ['', 'kind', 'x', '?kind=x'],
    ['', 'kind', null, ''],
    ['?project=a&look=ledger&theme=dark&size=10&junk', 'before', 'b', '?project=a&look=ledger&theme=dark&size=10&junk&before=b'],
    ['project=a&kind=x&project=b', 'project', null, '?kind=x'],
    ['look=nord&&theme=dark', 'kind', 'k', '?look=nord&theme=dark&kind=k'],
    ['kind=old&look=nord', 'kind', 'new', '?look=nord&kind=new'],
  ];
  for (const [search, name, value, expected] of cases) {
    assert.equal(parseQuery(search).with(name, value), expected, `${search} ${name}=${value}`);
  }
});

test('settings keep only look, theme and live, in order and as received', () => {
  const cases: [string, string][] = [
    ['', ''],
    ['look=nord&theme=dark&project=a&before=x', '?look=nord&theme=dark'],
    ['live=off&project=alpha&kind=x', '?live=off'],
    ['project=a&junk&theme', ''],
  ];
  for (const [search, expected] of cases) assert.equal(parseQuery(search).settings(), expected, search);
});

test('a tz the old page wrote is dropped from every link: the zone is the browser\'s', () => {
  const query = parseQuery('?look=nord&tz=60&project=a');
  assert.equal(query.settings(), '?look=nord');
  assert.equal(query.with('kind', 'k'), '?look=nord&project=a&kind=k');
});

test('get reads the first value of a name, and a segment without = never matches', () => {
  const query = parseQuery('project=&project=b&kind&=x');
  assert.equal(query.get('project'), '');
  assert.equal(query.get('kind'), null);
  assert.equal(query.get('size'), null);
  assert.equal(parseQuery('a=1&a=2').get('a'), '1');
});

test('rawQuery keeps tz where parseQuery drops it, so a rewritten address loses only what it names', () => {
  assert.equal(rawQuery('?look=nord&tz=60&&project=a').with('look', null), '?tz=60&project=a');
  assert.equal(rawQuery('?look=nord').with('look', null), '');
  assert.equal(rawQuery('tz=60').segments.length, 1);
});

test('two queries differ only in the open Child when what is not open, tab or log is the same', () => {
  const cases: [string, string, boolean][] = [
    ['', 'open=demo-1', true],
    ['open=demo-1', '', true],
    ['open=demo-1&tab=1', 'open=demo-1&tab=0&log=raw', true],
    ['look=nord&open=demo-1', 'look=nord', true],
    ['look=nord&open=demo-1', 'open=demo-1&look=nord', true],
    ['', '', true],
    ['look=nord', 'look=ledger&open=demo-1', false],
    ['size=10', 'open=demo-1', false],
    ['project=a&open=demo-1', 'project=b&open=demo-1', false],
  ];
  for (const [from, to, expected] of cases) {
    assert.equal(differsOnlyInOpenChild(parseQuery(from), parseQuery(to)), expected, `${from} -> ${to}`);
  }
});
