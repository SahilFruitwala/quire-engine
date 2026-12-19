// Decides the next version from a merge commit message and applies it.
//
//   node scripts/release.mjs plan  --message "<msg>" --actor <login> --current <x.y.z>
//   node scripts/release.mjs apply --version <x.y.z>
//
// `plan` prints `bump=<major|minor|patch|none>`, `version=<x.y.z>` and `reason=<text>`
// lines (GITHUB_OUTPUT format). `apply` writes the version into Cargo.toml,
// Cargo.lock and package.json.
//
// Markers in the commit message: #major, #minor, #patch (highest wins, #patch is the
// default). #skip (or [skip release]) publishes nothing, but only when the actor is in
// RELEASE_SKIP_USERS (comma separated); for anyone else it is ignored.
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const RANK = { patch: 1, minor: 2, major: 3 };

export function planRelease({ message = "", actor = "", current, skipUsers = "" }) {
  if (!/^\d+\.\d+\.\d+$/.test(current ?? "")) throw new Error(`bad current version: ${current}`);
  const allowed = skipUsers.split(",").map((s) => s.trim().toLowerCase()).filter(Boolean);
  const wantsSkip = /(^|[\s(\[])#skip\b|\[skip release\]/i.test(message);
  if (wantsSkip) {
    if (allowed.includes(actor.toLowerCase())) {
      return { bump: "none", version: current, reason: `skip requested by ${actor}` };
    }
  }
  let bump = "patch";
  for (const m of message.matchAll(/(^|[\s(\[])#(major|minor|patch)\b/gi)) {
    const kind = m[2].toLowerCase();
    if (RANK[kind] > RANK[bump]) bump = kind;
  }
  const found = /(^|[\s(\[])#(major|minor|patch)\b/i.test(message);
  const [a, b, c] = current.split(".").map(Number);
  const version = bump === "major" ? `${a + 1}.0.0` : bump === "minor" ? `${a}.${b + 1}.0` : `${a}.${b}.${c + 1}`;
  const note = wantsSkip ? " (#skip ignored: actor not allowed)" : "";
  return { bump, version, reason: (found ? `#${bump} marker` : "no marker, default patch") + note };
}

export function applyVersion(version) {
  const cargo = readFileSync("Cargo.toml", "utf8").replace(/^version = ".*"$/m, `version = "${version}"`);
  writeFileSync("Cargo.toml", cargo);
  const lock = readFileSync("Cargo.lock", "utf8").replace(
    /(name = "quire-engine"\nversion = )".*"/,
    `$1"${version}"`,
  );
  writeFileSync("Cargo.lock", lock);
  const pkg = JSON.parse(readFileSync("package.json", "utf8"));
  pkg.version = version;
  writeFileSync("package.json", JSON.stringify(pkg, null, 2) + "\n");
}

function arg(name) {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : undefined;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const cmd = process.argv[2];
  if (cmd === "plan") {
    const r = planRelease({
      message: arg("message") ?? "",
      actor: arg("actor") ?? "",
      current: arg("current"),
      skipUsers: process.env.RELEASE_SKIP_USERS ?? "",
    });
    console.log(`bump=${r.bump}\nversion=${r.version}\nreason=${r.reason}`);
  } else if (cmd === "apply") {
    applyVersion(arg("version"));
  } else {
    console.error("usage: release.mjs plan|apply");
    process.exit(2);
  }
}
