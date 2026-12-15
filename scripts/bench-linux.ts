import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve, join } from "node:path";

const [title, binary, ...args] = Bun.argv.slice(2);
if (process.platform !== "linux" || !process.env.DISPLAY || !title || !binary) {
  throw new Error("Uso: xvfb-run -a bun scripts/bench-linux.ts <título X11> <executável> [argumentos]");
}
const executable = resolve(binary);

function command(args: string[]) {
  const result = Bun.spawnSync(args, { timeout: 1_000 });
  if (!result.success) throw new Error(`Falha em ${args[0]}: ${result.stderr.toString().trim()}`);
  return result.stdout.toString().trim();
}

function procFile(pid: number, file: string) {
  try {
    return readFileSync(`/proc/${pid}/${file}`, "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT" ||
        (error as NodeJS.ErrnoException).code === "ESRCH") return "";
    throw error;
  }
}

function procStat(pid: number) {
  const stat = procFile(pid, "stat");
  return stat.slice(stat.lastIndexOf(")") + 2).trim().split(/\s+/);
}

function sample(group: number) {
  let pssKiB = 0;
  let counted = 0;
  let ticks = 0;
  for (const entry of readdirSync("/proc")) {
    const pid = Number(entry);
    if (!Number.isInteger(pid)) continue;
    const stat = procStat(pid);
    if (Number(stat[2]) !== group) continue;
    // utime, stime, cutime e cstime. Os dois últimos incluem filhos já coletados.
    ticks += stat.slice(11, 15).reduce((total, field) => total + Number(field), 0);
    if (stat[0] === "Z") continue;
    const pss = procFile(pid, "smaps_rollup").match(/^Pss:\s+(\d+) kB$/m);
    if (!pss) {
      const current = procStat(pid);
      if (Number(current[2]) === group && current[0] !== "Z") {
        throw new Error(`PSS indisponível para o PID ${pid}`);
      }
      continue;
    }
    pssKiB += Number(pss[1]);
    counted++;
  }
  if (counted === 0) throw new Error("Nenhum processo ativo no grupo medido");
  return { pssKiB, counted, ticks };
}

const ticksPerSec = Number(command(["getconf", "CLK_TCK"]));
if (!Number.isSafeInteger(ticksPerSec) || ticksPerSec <= 0) throw new Error("CLK_TCK inválido");
const repetitions = 5;
const settleMs = 1_000;
const idleMs = 3_000;
let interrupted = false;
for (const signal of ["SIGINT", "SIGTERM"] as const) {
  process.on(signal, () => { interrupted = true; });
}

function signalGroup(pid: number, signal: NodeJS.Signals) {
  try {
    process.kill(-pid, signal);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
  }
}

const profile = mkdtempSync(join(tmpdir(), "rusfty-bench-"));
const runs = [];
try {
  for (let run = 0; run < repetitions; run++) {
    if (interrupted) throw new Error("Medição interrompida");
    const start = performance.now();
    const child = Bun.spawn(["setsid", "--", executable, ...args], {
      env: {
        ...process.env,
        HOME: profile,
        XDG_CONFIG_HOME: join(profile, "config"),
        XDG_DATA_HOME: join(profile, "data"),
        XDG_CACHE_HOME: join(profile, "cache"),
        XDG_STATE_HOME: join(profile, "state"),
        WAYLAND_DISPLAY: undefined,
        WAYLAND_SOCKET: undefined,
      },
      stdout: "ignore",
      stderr: "inherit",
    });
    try {
      let windowMs: number | undefined;
      while (!interrupted && child.exitCode === null && performance.now() - start < 10_000) {
        const window = Bun.spawnSync(["xprop", "-name", title, "_NET_WM_PID"], { timeout: 1_000 });
        const pid = Number(window.stdout?.toString().match(/=\s*(\d+)/)?.[1]);
        if (window.success && Number.isInteger(pid) && Number(procStat(pid)[2]) === child.pid) {
          windowMs = performance.now() - start;
          break;
        }
        await Bun.sleep(40);
      }
      if (interrupted) throw new Error("Medição interrompida");
      if (windowMs === undefined) throw new Error("Janela X11 do grupo não observada em até 10 s");
      await Bun.sleep(settleMs);
      const before = sample(child.pid);
      const idleStart = performance.now();
      await Bun.sleep(idleMs);
      const after = sample(child.pid);
      const idleSeconds = (performance.now() - idleStart) / 1_000;
      if (interrupted) throw new Error("Medição interrompida");
      if (after.ticks < before.ticks) throw new Error("Contagem de CPU instável no grupo medido");
      runs.push({
        windowMs: Math.round(windowMs),
        idleCpuPercentOfOneCore: Number(((after.ticks - before.ticks) / ticksPerSec / idleSeconds * 100).toFixed(2)),
        idlePssKiB: after.pssKiB,
        idleProcesses: after.counted,
      });
    } finally {
      signalGroup(child.pid, "SIGTERM");
      await Promise.race([child.exited, Bun.sleep(500)]);
      signalGroup(child.pid, "SIGKILL");
      await child.exited;
    }
  }

  function median(field: keyof (typeof runs)[number]) {
    return runs.map(run => run[field]).sort((a, b) => a - b)[Math.floor(runs.length / 2)];
  }
  console.log(JSON.stringify({
    executable,
    sha256: Bun.CryptoHasher.hash("sha256", await Bun.file(executable).arrayBuffer(), "hex"),
    artifactBytes: statSync(executable).size,
    architecture: process.arch,
    kernel: command(["uname", "-r"]),
    cpu: readFileSync("/proc/cpuinfo", "utf8").match(/^model name\s*:\s*(.+)$/m)?.[1],
    settleMs,
    idleMs,
    runs,
    median: {
      windowMs: median("windowMs"),
      idleCpuPercentOfOneCore: median("idleCpuPercentOfOneCore"),
      idlePssKiB: median("idlePssKiB"),
      idleProcesses: median("idleProcesses"),
    },
  }, null, 2));
} finally {
  rmSync(profile, { recursive: true, force: true });
}
