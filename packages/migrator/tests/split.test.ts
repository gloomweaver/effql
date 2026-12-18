import { expect, test } from "vite-plus/test";
import { splitSqlStatements } from "../src/split.ts";

test("splits on top-level semicolons and drops empty statements", () => {
  expect(splitSqlStatements("select 1; select 2;\n;\n  select 3")).toEqual([
    "select 1",
    "select 2",
    "select 3",
  ]);
});

test("keeps semicolons inside strings and quoted identifiers", () => {
  expect(
    splitSqlStatements(`insert into t values ('a;b', 'it''s; fine'); select "weird;name" from t;`),
  ).toEqual([`insert into t values ('a;b', 'it''s; fine')`, `select "weird;name" from t`]);
});

test("handles E'' strings with backslash escapes", () => {
  expect(splitSqlStatements(`select E'a\\';b'; select 2`)).toEqual([
    `select E'a\\';b'`,
    "select 2",
  ]);
  // A plain string ending in a backslash is not an escape.
  expect(splitSqlStatements(`select 'C:\\'; select 2`)).toEqual([`select 'C:\\'`, "select 2"]);
});

test("keeps dollar-quoted bodies whole", () => {
  const fn = `create function f() returns int as $$ begin perform 1; return 2; end; $$ language plpgsql`;
  const tagged = `do $body$ begin raise notice '$$;'; end $body$`;
  expect(splitSqlStatements(`${fn};\n${tagged};`)).toEqual([fn, tagged]);
});

test("does not treat $1 parameters as dollar quotes", () => {
  expect(splitSqlStatements("prepare p as select $1::int; execute p(1)")).toEqual([
    "prepare p as select $1::int",
    "execute p(1)",
  ]);
});

test("ignores semicolons in line and nested block comments", () => {
  expect(
    splitSqlStatements("-- a; b\nselect 1; /* x; /* nested; */ y; */ select 2; -- trailing;"),
  ).toEqual(["-- a; b\nselect 1", "/* x; /* nested; */ y; */ select 2"]);
});

test("comment-only scripts produce no statements", () => {
  expect(splitSqlStatements("-- nothing\n/* here; */\n")).toEqual([]);
});

test("keeps BEGIN ATOMIC function bodies whole, including CASE ... END", () => {
  const fn = `create function g(x int) returns int language sql begin atomic select case when x > 0 then 1 else 0 end; select 2; end`;
  expect(splitSqlStatements(`${fn}; select 3;`)).toEqual([fn, "select 3"]);
});
