// Decoders for what the Dashboard's API answers. They accept exactly the shape the API is
// documented to answer and throw a DecodeError naming the JSON path of the first deviation, so a
// changed or hostile shape is never drawn.

export class DecodeError extends Error {
  path: string;
  constructor(path: string, problem: string) {
    super(`${path}: ${problem}`);
    this.name = 'DecodeError';
    this.path = path;
  }
}

export type Decoder<T> = (value: unknown, path: string) => T;
export type Decoded<D> = D extends Decoder<infer T> ? T : never;

const describe = (value: unknown): string =>
  value === null ? 'null' : Array.isArray(value) ? 'an array' : typeof value === 'object' ? 'an object' : typeof value;

export const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

export const string: Decoder<string> = (value, path) => {
  if (typeof value !== 'string') throw new DecodeError(path, `expected a string, got ${describe(value)}`);
  return value;
};

export const number: Decoder<number> = (value, path) => {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    throw new DecodeError(path, `expected a number, got ${describe(value)}`);
  }
  return value;
};

export const boolean: Decoder<boolean> = (value, path) => {
  if (typeof value !== 'boolean') throw new DecodeError(path, `expected a boolean, got ${describe(value)}`);
  return value;
};

export const nullable =
  <T>(inner: Decoder<T>): Decoder<T | null> =>
  (value, path) =>
    value === null ? null : inner(value, path);

export const array =
  <T>(item: Decoder<T>): Decoder<T[]> =>
  (value, path) => {
    if (!Array.isArray(value)) throw new DecodeError(path, `expected an array, got ${describe(value)}`);
    return value.map((element, index) => item(element, `${path}[${index}]`));
  };

/** An object whose keys are data (such as a Project's demand by kind), not fields of a shape. */
export const record =
  <T>(item: Decoder<T>): Decoder<Record<string, T>> =>
  (value, path) => {
    if (!isObject(value)) throw new DecodeError(path, `expected an object, got ${describe(value)}`);
    // fromEntries defines own properties, so a key such as `__proto__` is data, not a prototype.
    return Object.fromEntries(Object.entries(value).map(([key, element]) => [key, item(element, `${path}.${key}`)]));
  };

export const literal =
  <const W extends string>(...words: W[]): Decoder<W> =>
  (value, path) => {
    if (typeof value !== 'string' || !(words as string[]).includes(value)) {
      throw new DecodeError(path, `expected one of ${words.join(', ')}, got ${JSON.stringify(value)}`);
    }
    return value as W;
  };

export type Fields = Record<string, Decoder<unknown>>;
export type Shape<F extends Fields> = { [K in keyof F]: Decoded<F[K]> };

const shapeOf = <F extends Fields>(value: unknown, path: string, fields: F, ...also: string[]): Shape<F> => {
  if (!isObject(value)) throw new DecodeError(path, `expected an object, got ${describe(value)}`);
  const out: Record<string, unknown> = {};
  for (const [name, decode] of Object.entries(fields)) {
    if (!Object.hasOwn(value, name)) throw new DecodeError(`${path}.${name}`, 'missing field');
    out[name] = decode(value[name], `${path}.${name}`);
  }
  // After the fields, so a renamed one is reported as the missing field it is.
  for (const name of Object.keys(value)) {
    if (!Object.hasOwn(fields, name) && !also.includes(name)) throw new DecodeError(`${path}.${name}`, 'unexpected field');
  }
  return out as Shape<F>;
};

/** Every field is required (a nullable one present as `null`), and no other field is allowed. */
export const object =
  <F extends Fields>(fields: F): Decoder<Shape<F>> =>
  (value, path) =>
    shapeOf(value, path, fields);

/**
 * An object that says which of its shapes it is by the string at `tag`, as a Rust enum with
 * `#[serde(tag = ...)]` is written. The result carries the tag beside the case's own fields.
 */
export const tagged =
  <Tag extends string, C extends Record<string, Fields>>(
    tag: Tag,
    cases: C,
  ): Decoder<{ [K in keyof C & string]: { [T in Tag]: K } & Shape<C[K]> }[keyof C & string]> =>
  (value, path) => {
    if (!isObject(value)) throw new DecodeError(path, `expected an object, got ${describe(value)}`);
    if (!Object.hasOwn(value, tag)) throw new DecodeError(`${path}.${tag}`, 'missing field');
    const word = literal(...Object.keys(cases))(value[tag], `${path}.${tag}`);
    const fields = cases[word] as Fields;
    return { [tag]: word, ...shapeOf(value, path, fields, tag) } as never;
  };

/** The first of the shapes that reads, for an answer Rust writes as `#[serde(untagged)]`. */
export const oneOf =
  <const Ds extends Decoder<unknown>[]>(...decoders: Ds): Decoder<Decoded<Ds[number]>> =>
  (value, path) => {
    const problems: string[] = [];
    for (const decode of decoders) {
      try {
        return decode(value, path) as Decoded<Ds[number]>;
      } catch (error) {
        if (!(error instanceof DecodeError)) throw error;
        problems.push(error.message);
      }
    }
    throw new DecodeError(path, `matches none of the expected shapes (${problems.join('; ')})`);
  };

/** Decode a whole answer, naming its root `$`. */
export const decodeWith = <T>(decode: Decoder<T>, json: unknown): T => decode(json, '$');
