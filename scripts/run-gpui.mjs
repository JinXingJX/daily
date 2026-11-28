import { execFileSync, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const repository = fileURLToPath(new URL("../", import.meta.url));
const nativeManifest = "crates/daily-desktop-gpui/Cargo.toml";
const cargoArgs = ["+1.98.1"];
const [mode, ...args] = process.argv.slice(2);

function buildSidecar() {
  const output = execFileSync("cargo", [...cargoArgs, "build", "--locked", "-p", "daily-app-server",
    "--features", "native-plugins", "--message-format=json-render-diagnostics"], {
    cwd: repository,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
    maxBuffer: 16 * 1024 * 1024,
  });
  const build = output.trimEnd().split("\n").map((line) => JSON.parse(line));
  const binary = build.find((message) => message.reason === "compiler-artifact"
    && message.executable && message.target.name === "daily-app-server");
  if (!binary) throw new Error("Cargo did not produce the Daily sidecar.");
  return binary.executable;
}

try {
  if (mode !== "run" && mode !== "build") throw new Error("Usage: node scripts/run-gpui.mjs <run|build> [workspace]");
  const sidecar = buildSidecar();
  const result = spawnSync("cargo", [...cargoArgs, mode, "--locked", "--manifest-path", nativeManifest,
    "--features", "runtime-shaders", ...(mode === "run" ? ["--", ...args] : args)], {
    cwd: repository,
    env: { ...process.env, DAILY_APP_SERVER: sidecar },
    stdio: "inherit",
  });
  if (result.error) throw result.error;
  process.exitCode = result.status ?? 1;
} catch (error) {
  console.error(error.message);
  process.exitCode = error.status || 1;
}
