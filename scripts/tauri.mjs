import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rename, rm } from "node:fs/promises";
import { join } from "node:path";

const { library, cacheDirectory } = JSON.parse(
  await readFile(new URL("../src-tauri/semantic-runtime.json", import.meta.url), "utf8"),
);
const [, version] = /^libonnxruntime\.(\d+\.\d+\.\d+)\.dylib$/.exec(library);
const releases = {
  "aarch64-apple-darwin": {
    arch: "arm64",
    archiveHash: "370c49770e2e1f243e17c7b227bb7f4b3da793b847d02f38016dc0e46c30fbe1",
    libraryHash: "183dca3132c8f0e2f0a1a30da3bcf7dee634cd6a7d5bf99b47f3d7ffe2791799",
  },
  "x86_64-apple-darwin": {
    arch: "x86_64",
    archiveHash: "6536e36d7ea92e32d53dad7ddd0fdf10be5b62d1dace85a13e1295ff81e9b5d4",
    libraryHash: "f06335b436437d9efcdbc4ced5f1c27f1bc3ced9ffddf1c1913e7200613ea2c1",
  },
  "universal-apple-darwin": {
    arch: "universal2",
    archiveHash: "b0289ddbc32f76e5d385abc7b74cc7c2c51cdf2285b7d118bf9d71206e5aee3a",
    libraryHash: "7d17a13a4a3b13273621077efa6c888ef1db454a4086d565a2f2d54a5b601ae5",
  },
};
const notices = {
  LICENSE: "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c",
  "ThirdPartyNotices.txt": "cf7342f7ba482ef715ae58f5f497a8d3564fa255164175aea324cd293c5701a0",
};

async function sha256(file) {
  return createHash("sha256").update(await readFile(file)).digest("hex");
}

async function prepareRuntime(target) {
  const { arch, archiveHash, libraryHash } = releases[target];
  const relative = `${cacheDirectory}/${target}`;
  const directory = join("src-tauri", relative);
  const files = { [library]: libraryHash, ...notices };
  const checks = await Promise.all(
    Object.entries(files).map(async ([name, expected]) =>
      (await sha256(join(directory, name)).catch(() => null)) === expected,
    ),
  );
  if (checks.every(Boolean)) return relative;

  await mkdir(directory, { recursive: true });
  const staging = await mkdtemp(join(directory, ".prepare-"));
  const release = `onnxruntime-osx-${arch}-${version}`;
  const archive = join(staging, `${release}.tgz`);
  try {
    execFileSync("curl", [
      "-fLsS", "--retry", "3", "--retry-all-errors", "--connect-timeout", "15", "--max-time", "120",
      "-o", archive,
      `https://github.com/microsoft/onnxruntime/releases/download/v${version}/${release}.tgz`,
    ], { stdio: "inherit" });
    if (await sha256(archive) !== archiveHash) {
      throw new Error(`ONNX Runtime 压缩包校验失败（${target}）`);
    }
    const members = { [library]: `lib/${library}`, LICENSE: "LICENSE", "ThirdPartyNotices.txt": "ThirdPartyNotices.txt" };
    execFileSync("tar", [
      "-xzf", archive, "-C", staging, ...Object.values(members).map(member => `${release}/${member}`),
    ], { stdio: "inherit" });
    for (const [name, member] of Object.entries(members)) {
      const file = join(staging, release, member);
      if (await sha256(file) !== files[name]) {
        throw new Error(`ONNX Runtime 文件校验失败（${name}）`);
      }
      await rename(file, join(directory, name));
    }
    return relative;
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
}

function targetFor(options) {
  const option = options.findIndex(value => value === "--target" || value === "-t");
  if (option !== -1) return options[option + 1];
  const explicit = options.find(value => value.startsWith("--target="));
  if (explicit) return explicit.slice("--target=".length);
  if (process.env.CARGO_BUILD_TARGET) return process.env.CARGO_BUILD_TARGET;
  return execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (.+)$/m)?.[1];
}

async function main() {
  const [command, ...args] = process.argv.slice(2);
  const separator = args.indexOf("--");
  const options = separator < 0 ? args : args.slice(0, separator);
  const runnerArgs = separator < 0 ? [] : args.slice(separator);
  const showingHelp = options.some(value => ["--help", "-h", "--version", "-V"].includes(value));
  const preparesRuntime = ["dev", "build", "bundle", "prepare-semantic-runtime"].includes(command);
  if (process.platform === "darwin" && preparesRuntime && !showingHelp) {
    const target = targetFor(options);
    if (Object.hasOwn(releases, target)) {
      const relative = await prepareRuntime(target);
      if (command === "build" || command === "bundle") {
        options.push("--config", JSON.stringify({
          bundle: {
            // Tauri signs dylibs listed as frameworks before signing Deskmon.
            macOS: { frameworks: [`./${relative}/${library}`] },
            resources: Object.fromEntries(
              Object.keys(notices).map(name => [`${relative}/${name}`, `licenses/onnxruntime/${name}`]),
            ),
          },
        }));
      }
    }
  }
  if (command !== "prepare-semantic-runtime") {
    execFileSync("tauri", command ? [command, ...options, ...runnerArgs] : [], { stdio: "inherit" });
  }
}

try {
  await main();
} catch (error) {
  if (!error.status) console.error(error.message);
  process.exitCode = error.status || 1;
}
