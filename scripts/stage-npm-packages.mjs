#!/usr/bin/env node
"use strict";

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const TARGETS = [
  {
    id: "darwin-arm64",
    pkgName: "@futuretea/tea-workflow-darwin-arm64",
    rustTarget: "aarch64-apple-darwin",
    os: ["darwin"],
    cpu: ["arm64"],
    binName: "tea-workflow",
  },
  {
    id: "darwin-x64",
    pkgName: "@futuretea/tea-workflow-darwin-x64",
    rustTarget: "x86_64-apple-darwin",
    os: ["darwin"],
    cpu: ["x64"],
    binName: "tea-workflow",
  },
  {
    id: "linux-x64-gnu",
    pkgName: "@futuretea/tea-workflow-linux-x64-gnu",
    rustTarget: "x86_64-unknown-linux-gnu",
    os: ["linux"],
    cpu: ["x64"],
    libc: ["glibc"],
    binName: "tea-workflow",
  },
  {
    id: "linux-arm64-gnu",
    pkgName: "@futuretea/tea-workflow-linux-arm64-gnu",
    rustTarget: "aarch64-unknown-linux-gnu",
    os: ["linux"],
    cpu: ["arm64"],
    libc: ["glibc"],
    binName: "tea-workflow",
  },
  {
    id: "win32-x64-msvc",
    pkgName: "@futuretea/tea-workflow-win32-x64-msvc",
    rustTarget: "x86_64-pc-windows-msvc",
    os: ["win32"],
    cpu: ["x64"],
    binName: "tea-workflow.exe",
  },
];

function parseArgs(argv) {
  const opts = {
    version: null,
    artifactsDir: null,
    outDir: path.join(REPO_ROOT, "dist/npm"),
    only: null,
    checkOnly: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--version") opts.version = argv[++i];
    else if (arg === "--artifacts-dir") opts.artifactsDir = path.resolve(argv[++i]);
    else if (arg === "--out-dir") opts.outDir = path.resolve(argv[++i]);
    else if (arg === "--only") opts.only = argv[++i];
    else if (arg === "--check-only") opts.checkOnly = true;
    else throw new Error(`unknown argument: ${arg}`);
  }
  return opts;
}

function readCargoVersion() {
  const toml = fs.readFileSync(path.join(REPO_ROOT, "Cargo.toml"), "utf8");
  const match = toml.match(/^version\s*=\s*"([^"]+)"/m);
  if (!match) throw new Error("failed to read package version from Cargo.toml");
  return match[1];
}

function loadAndValidateMainPackage(expectedVersion) {
  const cargoVersion = readCargoVersion();
  const version = expectedVersion || cargoVersion;
  if (version !== cargoVersion) {
    throw new Error(`version mismatch: --version (${version}) != Cargo.toml (${cargoVersion})`);
  }

  const mainPkg = JSON.parse(
    fs.readFileSync(path.join(REPO_ROOT, "npm/tea-workflow/package.json"), "utf8")
  );
  if (mainPkg.version !== version) {
    throw new Error(
      `version mismatch: npm/tea-workflow/package.json (${mainPkg.version}) != ${version}`
    );
  }

  const optDeps = mainPkg.optionalDependencies || {};
  const expectedKeys = TARGETS.map((t) => t.pkgName).sort();
  const actualKeys = Object.keys(optDeps).sort();
  if (
    expectedKeys.length !== actualKeys.length ||
    expectedKeys.some((k, idx) => k !== actualKeys[idx])
  ) {
    throw new Error(
      `optionalDependencies keys mismatch: expected [${expectedKeys.join(", ")}], got [${actualKeys.join(", ")}]`
    );
  }
  for (const key of expectedKeys) {
    if (optDeps[key] !== version) {
      throw new Error(
        `optionalDependencies version mismatch for ${key}: ${optDeps[key]} != ${version}`
      );
    }
  }
  return { version, mainPkg };
}

function stagePlatformPackage(target, version, artifactsDir, outDir, mainPkg) {
  const srcBin = path.join(artifactsDir, target.rustTarget, target.binName);
  if (!fs.existsSync(srcBin)) {
    throw new Error(`missing built binary for ${target.id}: ${srcBin}`);
  }
  const pkgDir = path.join(outDir, `tea-workflow-${target.id}`);
  const binDir = path.join(pkgDir, "bin");
  fs.mkdirSync(binDir, { recursive: true });

  const dstBin = path.join(binDir, target.binName);
  fs.copyFileSync(srcBin, dstBin);
  if (!target.binName.endsWith(".exe")) {
    fs.chmodSync(dstBin, 0o755);
  }

  const manifest = {
    name: target.pkgName,
    version,
    description: `Prebuilt ${target.id} binary for @futuretea/tea-workflow`,
    license: mainPkg.license,
    repository: mainPkg.repository,
    os: target.os,
    cpu: target.cpu,
    ...(target.libc ? { libc: target.libc } : {}),
    preferUnplugged: true,
    files: ["bin/", "LICENSE"],
    publishConfig: { access: "public" },
  };
  fs.writeFileSync(path.join(pkgDir, "package.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  fs.copyFileSync(path.join(REPO_ROOT, "LICENSE"), path.join(pkgDir, "LICENSE"));
}

const GITHUB_REPO_URL = "https://github.com/futuretea/tea-workflow";
const PACKAGED_RELATIVE_TARGETS = new Set(["LICENSE"]);

function rewriteRelativeLinkTarget(rawTarget, version, isImage) {
  if (/^(?:[a-z][a-z0-9+.-]*:|#|\/)/i.test(rawTarget)) {
    return rawTarget;
  }
  const cleanTarget = rawTarget.replace(/^(?:\.\/)+/, "");
  const pathOnly = cleanTarget.split(/[?#]/)[0];
  if (!pathOnly || PACKAGED_RELATIVE_TARGETS.has(pathOnly)) {
    return rawTarget;
  }
  const kind = isImage ? "raw" : "blob";
  return `${GITHUB_REPO_URL}/${kind}/v${version}/${cleanTarget}`;
}

function updateFenceState(line, openFence) {
  const match = line.match(/^\s{0,3}(`{3,}|~{3,})(.*)$/);
  if (!match) return { toggled: false, openFence };
  const [, marker, rest] = match;
  const ch = marker[0];
  if (!openFence) {
    if (ch === "`" && rest.includes("`")) return { toggled: false, openFence };
    return { toggled: true, openFence: { ch, len: marker.length } };
  }
  if (ch === openFence.ch && marker.length >= openFence.len && rest.trim() === "") {
    return { toggled: true, openFence: null };
  }
  return { toggled: false, openFence };
}

function rewriteLinksOutsideCode(line, version) {
  return line.replace(
    /(`+[^`]*`+)|(!?\[(?:`[^`\n]*`|[^\]\n])*\]\()([^)\s]+)((?:\s+(?:"[^"]*"|'[^']*'))?\))/g,
    (match, codeSpan, prefix, target, suffix) => {
      if (codeSpan) return codeSpan;
      const isImage = prefix.startsWith("!");
      const rewritten = rewriteRelativeLinkTarget(target, version, isImage);
      return rewritten === target ? match : `${prefix}${rewritten}${suffix}`;
    }
  );
}

function rewriteReadmeRelativeLinks(markdown, version) {
  let openFence = null;
  return markdown
    .split("\n")
    .map((line) => {
      const next = updateFenceState(line, openFence);
      openFence = next.openFence;
      if (next.toggled || openFence) return line;
      return rewriteLinksOutsideCode(line, version);
    })
    .join("\n");
}

function stageMainPackage(version, outDir, mainPkg) {
  const mainDir = path.join(outDir, "tea-workflow");
  fs.mkdirSync(path.join(mainDir, "bin"), { recursive: true });

  fs.writeFileSync(path.join(mainDir, "package.json"), `${JSON.stringify(mainPkg, null, 2)}\n`);

  const dstLauncher = path.join(mainDir, "bin/tea-workflow.js");
  fs.copyFileSync(path.join(REPO_ROOT, "npm/tea-workflow/bin/tea-workflow.js"), dstLauncher);
  fs.chmodSync(dstLauncher, 0o755);
  const rawReadme = fs.readFileSync(path.join(REPO_ROOT, "README.md"), "utf8");
  fs.writeFileSync(
    path.join(mainDir, "README.md"),
    rewriteReadmeRelativeLinks(rawReadme, version)
  );
  fs.copyFileSync(path.join(REPO_ROOT, "LICENSE"), path.join(mainDir, "LICENSE"));
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const { version, mainPkg } = loadAndValidateMainPackage(opts.version);

  if (opts.checkOnly) {
    console.log(
      `Versions OK: Cargo.toml == @futuretea/tea-workflow@${version} (5 optionalDependencies)`
    );
    return;
  }
  if (!opts.artifactsDir) {
    throw new Error(
      "--artifacts-dir is required (directory containing <rustTarget>/tea-workflow[.exe])"
    );
  }

  const selected = opts.only ? TARGETS.filter((t) => t.id === opts.only) : TARGETS;
  if (selected.length === 0) {
    throw new Error(`unknown --only target id: ${opts.only}`);
  }

  fs.rmSync(opts.outDir, { recursive: true, force: true });
  fs.mkdirSync(opts.outDir, { recursive: true });

  for (const target of selected) {
    stagePlatformPackage(target, version, opts.artifactsDir, opts.outDir, mainPkg);
  }
  stageMainPackage(version, opts.outDir, mainPkg);

  console.log(
    `Staged ${selected.length} platform package(s) + @futuretea/tea-workflow@${version} in ${opts.outDir}`
  );
}

main();
