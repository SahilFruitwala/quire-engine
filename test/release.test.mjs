import { test } from "node:test";
import assert from "node:assert/strict";
import { planRelease } from "../scripts/release.mjs";

const base = { current: "0.1.0", actor: "someone", skipUsers: "owner" };

test("markers pick the bump, highest wins", () => {
  assert.equal(planRelease({ ...base, message: "feat: x #minor" }).version, "0.2.0");
  assert.equal(planRelease({ ...base, message: "fix #patch" }).version, "0.1.1");
  assert.equal(planRelease({ ...base, message: "big #major" }).version, "1.0.0");
  assert.equal(planRelease({ ...base, message: "#patch and #minor" }).version, "0.2.0");
  assert.equal(planRelease({ ...base, message: "#minor #major" }).version, "1.0.0");
});

test("no marker defaults to patch", () => {
  const r = planRelease({ ...base, message: "chore: tidy" });
  assert.deepEqual([r.bump, r.version], ["patch", "0.1.1"]);
});

test("#skip works only for allowed users", () => {
  const ok = planRelease({ ...base, actor: "Owner", message: "docs #skip" });
  assert.deepEqual([ok.bump, ok.version], ["none", "0.1.0"]);
  const no = planRelease({ ...base, message: "docs #skip" });
  assert.equal(no.bump, "patch");
  assert.match(no.reason, /ignored/);
  assert.equal(planRelease({ ...base, actor: "owner", message: "x [skip release]" }).bump, "none");
});

test("hashes inside words or issue numbers are not markers", () => {
  assert.equal(planRelease({ ...base, message: "fix issue#major-ish and #12" }).bump, "patch");
});
