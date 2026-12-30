// Hand-written because there is no @types/node without an npm registry (ADR 0012).
declare module 'node:assert/strict' {
  const assert: {
    equal(actual: unknown, expected: unknown, message?: string): void;
    deepEqual(actual: unknown, expected: unknown, message?: string): void;
    match(value: string, pattern: RegExp, message?: string): void;
    ok(value: unknown, message?: string): asserts value;
    throws(fn: () => unknown, expected?: (error: unknown) => boolean, message?: string): void;
  };
  export default assert;
}

declare module 'node:fs' {
  export function readFileSync(path: URL | string, encoding: 'utf8'): string;
}

declare module 'node:test' {
  export function test(name: string, fn: () => void | Promise<void>): void;
}
