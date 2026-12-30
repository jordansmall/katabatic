import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { DecodeError } from './decode.ts';
import { decodeActionFailure, decodeAccepted, decodeRequestAnswer, statusMark, CONTROLS, PAUSE_LENGTH, failureText, pauseMark, refusalText, requestMark } from './actions.ts';

test('the controls keep the accessible names the page had before the app', () => {
  assert.equal(CONTROLS.checkNow, 'Check for work now');
  assert.equal(CONTROLS.tryAgain, 'Try again now');
  assert.equal(CONTROLS.pause, 'Pause');
  assert.equal(CONTROLS.resume, 'Resume');
});

test('the pause length input says what a length is and what leaving it empty does', () => {
  assert.equal(PAUSE_LENGTH.label, 'Pause for');
  assert.equal(PAUSE_LENGTH.hint, 'A whole number of s, m, h or d, like 2h or 30m. Leave it empty for the longest pause the description allows.');
  assert.equal(PAUSE_LENGTH.example, '2h');
});

test('a Request being asked or written is a busy mark that names what is waited for', () => {
  assert.deepEqual(requestMark('check-now', 'demo', { stage: 'asked' }), {
    text: 'Asking Katabatic to check demo for work now.',
    tone: 'muted',
    busy: true,
  });
  assert.deepEqual(requestMark('try-again', 'demo', { stage: 'asked' }), {
    text: 'Asking Katabatic to try demo again now.',
    tone: 'muted',
    busy: true,
  });
  assert.deepEqual(requestMark('check-now', 'demo', { stage: 'written' }), {
    text: 'Request to check demo for work now written. Waiting for Katabatic to take it up.',
    tone: 'muted',
    busy: true,
  });
});

test('a Request taken up is settled; one never answered is stale and says Katabatic did not answer in time', () => {
  assert.deepEqual(requestMark('check-now', 'demo', { stage: 'taken-up' }), {
    text: 'Katabatic took up the request to check demo for work now.',
    tone: 'muted',
    busy: false,
  });
  assert.deepEqual(requestMark('try-again', 'demo', { stage: 'stale' }), {
    text: 'Katabatic did not answer the request to try demo again now in time. It may not be running; try again.',
    tone: 'warning',
    busy: false,
  });
});

test('every refusal Katabatic can give has its own sentence, and an unknown word is named', () => {
  const sentences = {
    'no-such-project': 'No configured Project has that name.',
    disabled: 'The Project is disabled.',
    asleep: 'The Project is outside its Awake window.',
    'rate-limited': "The Project's probe is rate limited.",
    stale: 'The request was older than requests.maxAge when Katabatic read it.',
    unreadable: 'Katabatic could not read the request.',
    'not-backing-off': 'The Project is not Backing off, so there is nothing to try again.',
    'no-such-child': 'No running Child has that identity: it has ended or never ran.',
    paused: 'The Project is Paused. Resume it first.',
  };
  for (const [word, sentence] of Object.entries(sentences)) assert.equal(refusalText(word), sentence, word);
  assert.equal(refusalText('too-sunny'), 'Katabatic refused it for a reason this Dashboard has no wording for: too-sunny.');
});

test('a refused Request is a settled mark with the reason in words', () => {
  assert.deepEqual(requestMark('try-again', 'demo', { stage: 'refused', reason: 'not-backing-off' }), {
    text: 'Katabatic refused the request to try demo again now. The Project is not Backing off, so there is nothing to try again.',
    tone: 'warning',
    busy: false,
  });
});

test('every way an action POST fails has its own sentence', () => {
  const errors = {
    'not-running': 'Katabatic is not running, so nothing can be asked of it.',
    'stale-page': 'This page is out of date. Reload it and try again.',
    'cannot-write': 'The Dashboard could not write it under the state root.',
    'cannot-tell': 'The Dashboard could not tell whether Katabatic is running.',
    'no-description': 'The Applied build has no description to read the pause rules from.',
    'actions-off': 'Actions are turned off for this Dashboard.',
    'other-origin': 'The action came from another origin, so the Dashboard refused it.',
    'no-token': 'The action carried no token, so the Dashboard refused it. Reload the page.',
    'not-json': 'The Dashboard refused an action that was not JSON.',
    'too-large': 'The Dashboard refused an action that was too large.',
    'no-length': 'The Dashboard refused an action that gave no length.',
    'bad-body': 'The Dashboard did not understand the action.',
  };
  for (const [word, sentence] of Object.entries(errors)) {
    assert.equal(failureText({ failed: 'error', word }), sentence, word);
  }
  assert.equal(failureText({ failed: 'error', word: 'too-sunny' }), 'The Dashboard failed it for a reason this page has no wording for: too-sunny.');
  assert.equal(failureText({ failed: 'network' }), 'The Dashboard did not answer. Check that it is still running, then try again.');
});

test('every refusal of a pause has its own sentence', () => {
  const refused = {
    undeclared: 'No declared Project has that name.',
    disabled: 'The Project is disabled, so it cannot be paused.',
    'too-long': 'That is longer than the description allows a pause to be.',
    'ends-too-far': 'The pause would end later than the description allows.',
    'not-a-length': 'That is not a length: give a whole number of s, m, h or d, like 90m.',
  };
  for (const [word, sentence] of Object.entries(refused)) {
    assert.equal(failureText({ failed: 'refused', word }), sentence, word);
  }
  assert.equal(failureText({ failed: 'refused', word: 'odd' }), 'The pause was refused for a reason this page has no wording for: odd.');
});

test('a pause or resume is busy while asked, shows no mark once done, and says why it failed', () => {
  assert.deepEqual(pauseMark('pause', 'demo', { stage: 'asked' }), { text: 'Pausing demo.', tone: 'muted', busy: true });
  assert.deepEqual(pauseMark('resume', 'demo', { stage: 'asked' }), { text: 'Resuming demo.', tone: 'muted', busy: true });
  assert.equal(pauseMark('pause', 'demo', { stage: 'done' }), null);
  assert.deepEqual(pauseMark('resume', 'demo', { stage: 'failed', failure: { failed: 'error', word: 'not-running' } }), {
    text: 'Could not resume demo. Katabatic is not running, so nothing can be asked of it.',
    tone: 'failure',
    busy: false,
  });
  assert.deepEqual(pauseMark('pause', 'demo', { stage: 'failed', failure: { failed: 'refused', word: 'too-long' } }), {
    text: 'Could not pause demo. That is longer than the description allows a pause to be.',
    tone: 'failure',
    busy: false,
  });
});

test('an answer that could not be read says the action may have been done, and a bare status names the status', () => {
  assert.equal(
    failureText({ failed: 'error', word: 'unreadable-answer' }),
    "The Dashboard's answer could not be read, so it may already have been done. Look at the page, then try again if it was not.",
  );
  assert.equal(failureText({ failed: 'error', word: 'http-502' }), 'The Dashboard answered with status 502 and no reason, so nothing was done.');
});

test('a Request whose POST failed says why, settled, and a lost answer is a failure', () => {
  assert.deepEqual(requestMark('check-now', 'demo', { stage: 'failed', failure: { failed: 'error', word: 'stale-page' } }), {
    text: 'Could not ask Katabatic to check demo for work now. This page is out of date. Reload it and try again.',
    tone: 'failure',
    busy: false,
  });
});

const fixture = (name: string): unknown =>
  JSON.parse(readFileSync(new URL(`../../../../../tests/fixtures/dashboard-api/${name}.json`, import.meta.url), 'utf8'));

test('the golden accepted answers decode to the Request id and the seconds it has to be answered', () => {
  for (const name of ['accepted.check-now', 'accepted.try-again']) {
    const accepted = decodeAccepted(fixture(name));
    assert.equal(typeof accepted.id, 'string', name);
    assert.ok(Number.isInteger(accepted.maxAge) && accepted.maxAge >= 1, name);
  }
  assert.throws(() => decodeAccepted({ id: 'r-1' }), (error) => error instanceof DecodeError && error.path === '$.maxAge');
});

test('the golden request answers decode to pending, accepted, or refused with one reason word', () => {
  assert.deepEqual(decodeRequestAnswer(fixture('requestAnswer.pending')), { answer: 'pending' });
  assert.deepEqual(decodeRequestAnswer(fixture('requestAnswer.accepted')), { answer: 'accepted' });
  assert.deepEqual(decodeRequestAnswer(fixture('requestAnswer.refused')), { answer: 'refused', reason: 'no-such-child' });
});

test('a refusal this build has no word for is read as the word the event carries, else as unknown', () => {
  assert.deepEqual(decodeRequestAnswer(fixture('requestAnswer.unknown')), { answer: 'refused', reason: 'too-sunny' });
  const edited = fixture('requestAnswer.unknown') as any;
  edited.written = null;
  assert.deepEqual(decodeRequestAnswer(edited), { answer: 'refused', reason: 'unknown' });
});

test('a request answer of another shape is rejected', () => {
  assert.throws(() => decodeRequestAnswer({ answer: 'maybe' }), (error) => error instanceof DecodeError);
  assert.throws(() => decodeRequestAnswer({ answer: 'pending', at: 1 }), (error) => error instanceof DecodeError);
});

test('the golden action errors and the pause refusal decode to a failure, and a word of a later build is kept', () => {
  assert.deepEqual(decodeActionFailure(fixture('actionError.stale-page')), { failed: 'error', word: 'stale-page' });
  assert.deepEqual(decodeActionFailure(fixture('pauseRefused.undeclared')), { failed: 'refused', word: 'undeclared' });
  assert.deepEqual(decodeActionFailure({ error: 'too-sunny' }), { failed: 'error', word: 'too-sunny' });
  assert.throws(() => decodeActionFailure({ oops: 1 }), (error) => error instanceof DecodeError);
});

test("a card's one status region says each mark it has, the busy one busy and the worst one's tone", () => {
  const taken = requestMark('check-now', 'demo', { stage: 'taken-up' });
  const failed = pauseMark('pause', 'demo', { stage: 'failed', failure: { failed: 'network' } });
  assert.equal(statusMark([null, null]), null);
  assert.deepEqual(statusMark([taken, null]), taken);
  assert.deepEqual(statusMark([taken, failed]), { text: `${taken.text} ${failed?.text}`, tone: 'failure', busy: false });
  const asking = pauseMark('resume', 'demo', { stage: 'asked' });
  assert.deepEqual(statusMark([failed, asking])?.busy, true);
  assert.equal(statusMark([taken, asking])?.tone, 'muted');
});

test('an abort being asked or written is a busy mark that never says the Child is aborting', () => {
  const asked = requestMark('abort', 'c1', { stage: 'asked' });
  assert.deepEqual(asked, { text: 'Asking Katabatic to abort Child c1.', tone: 'muted', busy: true });
  const written = requestMark('abort', 'c1', { stage: 'written' });
  assert.deepEqual(written, {
    text: 'Request to abort Child c1 written. Waiting for Katabatic to take it up.',
    tone: 'muted',
    busy: true,
  });
  assert.ok(!/aborting/i.test(asked.text + written.text));
});

test('only an abort Katabatic took up is aborting; a refusal or silence says why, in place', () => {
  assert.deepEqual(requestMark('abort', 'c1', { stage: 'taken-up' }), {
    text: 'Aborting Child c1: Katabatic took up the request to abort it.',
    tone: 'muted',
    busy: false,
  });
  assert.deepEqual(requestMark('abort', 'c1', { stage: 'refused', reason: 'no-such-child' }), {
    text: 'Katabatic refused the request to abort Child c1. No running Child has that identity: it has ended or never ran.',
    tone: 'warning',
    busy: false,
  });
  assert.equal(
    requestMark('abort', 'c1', { stage: 'stale' }).text,
    'Katabatic did not answer the request to abort Child c1 in time. It may not be running; try again.',
  );
  assert.equal(
    requestMark('abort', 'c1', { stage: 'failed', failure: { failed: 'error', word: 'not-running' } }).text,
    'Could not ask Katabatic to abort Child c1. Katabatic is not running, so nothing can be asked of it.',
  );
});
