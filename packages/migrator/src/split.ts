/**
 * Splits a PostgreSQL script into individual statements.
 *
 * `@effect/sql-pg` 4 speaks only the extended query protocol, which accepts one
 * statement per query, so a migration file has to be split before it is sent.
 * The splitter understands enough of the PostgreSQL lexer to find the `;` that
 * end statements:
 *
 * - `'single'`, `E'escaped\''` and `"quoted identifier"` strings
 * - dollar-quoted bodies (`$$ ... $$`, `$fn$ ... $fn$`)
 * - `-- line` and nested `/* block *\/` comments
 * - SQL-standard function bodies (`BEGIN ATOMIC ... END`), including `CASE ... END`
 *   inside them
 *
 * Statements are returned trimmed, without their trailing `;`. Statements that
 * hold only comments or whitespace are dropped. psql meta-commands (`\i`,
 * `\set`) and `COPY ... FROM stdin` data blocks are not supported.
 *
 * @since 0.2.0
 */
export const splitSqlStatements = (script: string): Array<string> => {
  const statements: Array<string> = [];
  const length = script.length;
  let start = 0;
  let i = 0;
  let hasCode = false;
  // > 0 while inside a `BEGIN ATOMIC` body, counting open `BEGIN ATOMIC` / `CASE` blocks.
  let atomicDepth = 0;
  let previousWord = "";

  const flush = (end: number) => {
    if (hasCode) {
      statements.push(script.slice(start, end).trim());
    }
    start = end + 1;
    hasCode = false;
    previousWord = "";
  };

  while (i < length) {
    const ch = script[i]!;
    const next = script[i + 1];

    // -- line comment
    if (ch === "-" && next === "-") {
      const end = script.indexOf("\n", i + 2);
      i = end === -1 ? length : end + 1;
      continue;
    }

    // /* block comment */, which nests in PostgreSQL
    if (ch === "/" && next === "*") {
      let depth = 1;
      i += 2;
      while (i < length && depth > 0) {
        if (script[i] === "/" && script[i + 1] === "*") {
          depth++;
          i += 2;
        } else if (script[i] === "*" && script[i + 1] === "/") {
          depth--;
          i += 2;
        } else {
          i++;
        }
      }
      continue;
    }

    // 'string', E'string with \' escapes', "identifier"
    if (ch === "'" || ch === '"') {
      const backslashEscapes =
        ch === "'" &&
        i > 0 &&
        /[eE]/.test(script[i - 1]!) &&
        (i < 2 || !/[\w$]/.test(script[i - 2]!));
      hasCode = true;
      i++;
      while (i < length) {
        const c = script[i]!;
        if (backslashEscapes && c === "\\") {
          i += 2;
          continue;
        }
        if (c === ch) {
          if (script[i + 1] === ch) {
            i += 2;
            continue;
          }
          i++;
          break;
        }
        i++;
      }
      previousWord = "";
      continue;
    }

    // $tag$ dollar-quoted string $tag$ (not a $1 parameter, not part of an identifier)
    if (ch === "$" && (i === 0 || !/[\w$]/.test(script[i - 1]!))) {
      const tag = /^\$([A-Za-z_\u0080-\uffff][\w\u0080-\uffff]*)?\$/.exec(script.slice(i, i + 64));
      if (tag !== null) {
        const delimiter = tag[0];
        const end = script.indexOf(delimiter, i + delimiter.length);
        hasCode = true;
        i = end === -1 ? length : end + delimiter.length;
        previousWord = "";
        continue;
      }
    }

    // Keywords that open and close SQL-standard function bodies.
    if (/[A-Za-z_]/.test(ch) && (i === 0 || !/[\w$]/.test(script[i - 1]!))) {
      const word = /^[A-Za-z_][\w$]*/.exec(script.slice(i, i + 64))![0];
      const upper = word.toUpperCase();
      if (upper === "ATOMIC" && previousWord === "BEGIN") {
        atomicDepth++;
      } else if (atomicDepth > 0 && upper === "CASE") {
        atomicDepth++;
      } else if (atomicDepth > 0 && upper === "END") {
        atomicDepth--;
      }
      previousWord = upper;
      hasCode = true;
      i += word.length;
      continue;
    }

    if (ch === ";" && atomicDepth === 0) {
      flush(i);
      i++;
      continue;
    }

    if (!/\s/.test(ch)) {
      hasCode = true;
      previousWord = "";
    }
    i++;
  }

  flush(length);
  return statements;
};
