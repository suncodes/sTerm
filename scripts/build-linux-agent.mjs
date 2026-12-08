import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, copyFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const directory = join(root, "src-tauri/resources/linux-agent");
const targets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"];
const requested = process.argv.find(argument => argument.startsWith("--target="))?.slice(9);
const selected = requested ? targets.filter(target => target === requested) : targets;
if (!selected.length) throw new Error("Unsupported Linux helper architecture");
const inputs = ["linux-agent/Cargo.toml", "linux-agent/Cargo.lock", ...readdirSync(join(root, "linux-agent/src")).sort().map(name => "linux-agent/src/" + name)];
const sourceHash = createHash("sha256").update(inputs.map(name => name + "\n" + (existsSync(join(root, name)) ? readFileSync(join(root, name), "utf8").replaceAll("\r\n", "\n") : "")).join("\n")).digest("hex");
const manifestPath = join(directory, "manifest.json");
let manifest = existsSync(manifestPath) ? JSON.parse(readFileSync(manifestPath, "utf8")) : {};
if (manifest.sourceHash !== sourceHash) manifest = { protocolVersion: 2, sourceHash, artifacts: {} };
const checking = process.argv.includes("--check");
const compiler = spawnSync("rustc", ["--print", "sysroot"], { encoding: "utf8" });
const version = spawnSync("rustc", ["-vV"], { encoding: "utf8" });
const host = version.stdout?.match(/^host: (.+)$/m)?.[1];
const linker = join(compiler.stdout?.trim() ?? "", "lib/rustlib", host ?? "", "bin", process.platform === "win32" ? "rust-lld.exe" : "rust-lld");
for (const target of selected) {
  const name = "sterm-linux-agent-" + target;
  const destination = join(directory, name);
  const hash = file => createHash("sha256").update(readFileSync(file)).digest("hex");
  if (existsSync(destination) && manifest.artifacts[target]?.sha256 === hash(destination)) continue;
  if (checking) throw new Error("Missing or outdated WSL helper: " + target + ". Run npm run wsl-agent:build with both Rust musl targets installed.");
  if (!existsSync(linker)) throw new Error("Rust self-contained linker not found: " + linker);
  const result = spawnSync("cargo", ["build", "--locked", "--release", "--manifest-path", join(root, "linux-agent/Cargo.toml"), "--target", target], { cwd: join(root, "linux-agent"), stdio: "inherit", env: { ...process.env, CARGO_TARGET_DIR: join(root, "linux-agent/target"), ["CARGO_TARGET_" + target.toUpperCase().replaceAll("-", "_") + "_LINKER"]: linker } });
  if (result.status !== 0) process.exit(result.status ?? 1);
  mkdirSync(directory, { recursive: true });
  copyFileSync(join(root, "linux-agent/target", target, "release/sterm-linux-agent"), destination);
  manifest.artifacts[target] = { file: name, sha256: hash(destination) };
  writeFileSync(manifestPath, JSON.stringify(manifest, null, 2) + "\n");
}
console.log("WSL native helpers ready: " + selected.join(", "));
