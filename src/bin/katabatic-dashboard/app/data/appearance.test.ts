import assert from 'node:assert/strict';
import { test } from 'node:test';
import { remember, remembered } from './appearance.ts';

const withStorage = (storage: unknown, body: () => void): void => {
  Object.defineProperty(globalThis, 'localStorage', { value: storage, configurable: true });
  try {
    body();
  } finally {
    Reflect.deleteProperty(globalThis, 'localStorage');
  }
};

const memory = (): Record<string, unknown> => {
  const kept = new Map<string, string>();
  return {
    getItem: (key: string) => kept.get(key) ?? null,
    setItem: (key: string, value: string) => void kept.set(key, value),
    removeItem: (key: string) => void kept.delete(key),
  };
};

test('a choice is remembered under its own key, and Auto removes the stored theme', () => {
  withStorage(memory(), () => {
    assert.deepEqual(remembered(), { look: null, theme: null });
    remember({ look: 'gruvbox' });
    remember({ theme: 'dark' });
    assert.deepEqual(remembered(), { look: 'gruvbox', theme: 'dark' });
    remember({ theme: 'auto' });
    assert.deepEqual(remembered(), { look: 'gruvbox', theme: null });
  });
});

test('storage that throws is nothing remembered, and a choice that cannot be kept does not throw', () => {
  const refusing = new Proxy({}, { get: () => () => { throw new Error('denied'); } });
  withStorage(refusing, () => {
    assert.deepEqual(remembered(), { look: null, theme: null });
    remember({ look: 'nord', theme: 'light' });
    remember({ theme: 'auto' });
  });
});
