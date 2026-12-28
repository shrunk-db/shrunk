import { useEffect, useRef, useState } from "react";
import { ArrowDown, ArrowRight, ArrowUpRight, Pause, Play } from "lucide-react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import { AnimatedCounter, CodeBlock, Faq, GooeyNav, ScrollProgress, Section, StepPlayer } from "@/components/rare-ui";
import LiveDemo from "@/components/live-demo";

const NAV = [
  { id: "live", label: "Live" }, { id: "pipeline", label: "Pipeline" }, { id: "headers", label: "Headers" },
  { id: "codecs", label: "Codecs" }, { id: "build", label: "Start" }, { id: "faq", label: "FAQ" },
];
const SERIES = [
  { key: "cpu.load", block: "series/cpu.load, block 42", codec: "gorilla-rle", range: "0.31 .. 0.89", sum: "592.4", stored: "1.3 MiB", pct: 43.5, ratio: 2.3, note: "Noisy floating-point load readings across 200,000 points." },
  { key: "requests.total", block: "series/requests.total, block 87", codec: "predictor", range: "140,210 .. 141,233", sum: "144.1M", stored: "64.2 KiB", pct: 2.5, ratio: 48.7, note: "Monotonic counter with steady deltas across 200,000 points." },
  { key: "setpoint", block: "series/thermostat.setpoint, block 19", codec: "rle", range: "21.0 .. 21.5", sum: "21,632.0", stored: "14.7 KiB", pct: 2.5, ratio: 212.0, note: "Flat thermostat setpoint runs across 200,000 points." },
] as const;
const STEPS = [
  { label: "Buffer 1,024 readings", title: "Buffer 1,024 readings into an active block", body: "Incoming timestamp-value pairs append to a crash-safe write-ahead log (WAL) and fill an in-memory block of 1,024 readings (16,384 raw bytes).", metric: "Buffered readings", val: 1024, suffix: " pts", foot: "16,384 raw bytes before compression" },
  { label: "Race seven codecs", title: "Test applicable codecs and keep the smallest output", body: "When a block reaches 1,024 readings, shrunk tries each codec that fits the signal: Delta, RLE, Gorilla, Gorilla-RLE, Predictor, or Raw fallback.", metric: "Winning payload", val: 2418, suffix: " B", foot: "6.77x smaller than 16,384 raw bytes" },
  { label: "Seal 58-byte header", title: "Seal the immutable block beside a 58-byte header", body: "shrunk writes min/max timestamps, min/max values, reading count, finite sum, codec ID, and two CRC-32 checksums into a fixed 58-byte header.", metric: "Header overhead", val: 58, suffix: " B", foot: "0.45 bits per reading, checksums included" },
  { label: "Skip 194 of 196 blocks", title: "Prune blocks from headers before decompressing", body: "A 300-second query binary-searches block headers and decodes only the 2 overlapping blocks. Full-series averages decode 0 blocks by reading header sums and counts.", metric: "Blocks skipped", val: 194, suffix: " / 196", foot: "Only 2 blocks decoded for a 300s window" },
] as const;
const CODEC_RACE = [["raw", 16384, 100], ["delta", 6420, 39.2], ["gorilla", 3112, 19.0], ["gorilla-rle", 2418, 14.8]] as const;
const BLOCKS = Array.from({ length: 196 }, (_, i) => i);
const HEADERS = [
  ["t_min, t_max", "First and last 64-bit timestamp in the block", 16, "#3EE6B5"],
  ["v_min, v_max", "Lowest and highest value, ignored if NaN (missing or invalid numbers) is present", 16, "#2AB592"],
  ["sum", "Sum of all finite values for header-only averages", 8, "#218C73"],
  ["crc32 x 2", "Two CRC-32 checksums (codes that catch corruption) for header and payload", 8, "#4FA3E3"],
  ["count", "Number of readings stored in the block", 4, "#7C8FA6"],
  ["payload_len", "Byte length of the compressed payload that follows", 4, "#5D6F85"],
  ["codec, flags", "Codec ID, valid-sum flag, and NaN flag", 2, "#47576B"],
] as const;
const CODECS = [["cpu.load", "gorilla-rle, predictor", "200,000", "1.3 MiB", "2.3x"], ["requests.total", "predictor", "200,000", "64.2 KiB", "48.7x"], ["thermostat.setpoint", "rle", "200,000", "14.7 KiB", "212.0x"]] as const;
const CODE_TABS = [
  { label: "CLI demo", file: "shell", lang: "bash", hl: [4, 7], code: "git clone https://github.com/shrunk-db/shrunk.git\ncd shrunk\ncargo build --release\n./target/release/shrunk demo\n\n# Output on release build:\n# seeded 3 series x 200000 points in 76 ms; file 1.4 MiB (6.5x smaller)\n# blocks: 196 total, 2 visited, 2 decoded, 194 skipped" },
  { label: "Rust library", file: "src/main.rs", lang: "rust", hl: [5, 9], code: 'use shrunk::{Agg, Db, Point};\n\nfn main() -> shrunk::Result<()> {\n    let mut db = Db::open("./metrics.shrunk")?;\n    db.append("cpu.load", &[Point::new(1_735_905_600_000, 0.42)])?;\n    db.flush()?;\n\n    // Answered from 58-byte block headers when blocks are full:\n    let avg = db.aggregate("cpu.load", 0, i64::MAX, Agg::Avg)?;\n    println!("avg = {avg:?}");\n    Ok(())\n}' },
  { label: "HTTP service", file: "service.sh", lang: "bash", hl: [1, 5], code: 'docker build -t shrunk-server .\ndocker run --rm -p 8080:8080 -v "$PWD/data:/data" shrunk-server\n\n# Check service health:\ncurl -sS http://127.0.0.1:8080/healthz' },
];
const FAQ_ITEMS = [
  { id: "why-1024", q: "Why seal blocks every 1,024 readings?", a: "1,024 readings (16 KiB raw) is large enough for Gorilla, RLE, and predictor codecs to find tight patterns, yet small enough that a narrow time query only unpacks one or two blocks. At 58 bytes per block, header overhead stays at 0.45 bits per reading." },
  { id: "crash", q: "What happens if the process crashes before a block seals?", a: "Every write appends to a write-ahead log (WAL, a crash-recovery journal) before returning. On reopen, shrunk replays valid WAL records, checks CRC-32 checksums on every sealed block, and truncates any torn tail automatically." },
  { id: "gzip", q: "Why not just compress a CSV or JSON file with gzip?", a: "Gzip treats the whole file as one opaque byte stream, so reading a 5-minute window means decompressing everything before it. shrunk compresses each 1,024-point block independently and indexes every block with a 58-byte summary header." },
  { id: "nan", q: "How does shrunk handle NaN or invalid readings?", a: "Each 58-byte header carries explicit flags for valid sums and NaN presence. If a block contains NaN, shrunk disables min/max pruning on that block and falls back to exact per-point evaluation so queries never return wrong bounds." },
  { id: "server", q: "Is shrunk only an embedded library, or can I run it as a service?", a: "Both. The core crate compiles into a zero-dependency Rust library and CLI binary. The repository also includes shrunk-server, an optional HTTP service and Docker image built on the same single-file storage engine." },
];
const DOC_LINKS = [["Install guide", "https://github.com/shrunk-db/shrunk/blob/main/docs/Install.md"], ["Architecture", "https://github.com/shrunk-db/shrunk/blob/main/docs/Architecture.md"], ["Source on GitHub", "https://github.com/shrunk-db/shrunk"]] as const;

export default function App() {
  const [activeNav, setActiveNav] = useState(0);
  const [scrolled, setScrolled] = useState(false);
  const [sunPlaying, setSunPlaying] = useState(false);
  const [compactNav, setCompactNav] = useState(false);
  const [seriesIdx, setSeriesIdx] = useState(0);
  const [step, setStep] = useState(3);
  const [playing, setPlaying] = useState(false);
  const [queryMode, setQueryMode] = useState<"window" | "avg">("window");
  const [fieldIdx, setFieldIdx] = useState(0);
  const [codeIdx, setCodeIdx] = useState(0);
  const sunRef = useRef<HTMLVideoElement>(null);
  const reduced = useReducedMotion();
  // While an in-page navigation scrolls smoothly, the geometry mid-flight
  // matches no target section; suspend the scroll spy so the highlight does
  // not flicker back to an earlier section before settling. The expiry timer
  // runs independently of scroll events so a stalled scroll cannot leave the
  // highlight stuck until the next scroll.
  const spyLockRef = useRef<{ index: number; until: number } | null>(null);
  const spySyncRef = useRef<() => void>(() => {});
  const spyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const clearSpyLock = () => {
    if (spyTimerRef.current !== null) { clearTimeout(spyTimerRef.current); spyTimerRef.current = null; }
    spyLockRef.current = null;
  };

  const armSpyLock = (index: number) => {
    if (spyTimerRef.current !== null) clearTimeout(spyTimerRef.current);
    spyLockRef.current = { index, until: performance.now() + 3000 };
    spyTimerRef.current = setTimeout(() => { spyTimerRef.current = null; spyLockRef.current = null; spySyncRef.current(); }, 3000);
  };

  useEffect(() => {
    const sun = sunRef.current;
    if (sun) { sun.muted = true; void sun.play().catch(() => {}); }
    const mq = window.matchMedia("(max-width: 639px)");
    const syncMq = () => setCompactNav(mq.matches);
    syncMq(); mq.addEventListener("change", syncMq);
    let raf = 0;
    const sync = () => {
      setScrolled(window.scrollY > 32);
      let next = 0;
      NAV.forEach((s, i) => { const top = document.getElementById(s.id)?.getBoundingClientRect().top; if (top !== undefined && top <= 120) next = i; });
      if (window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 4) next = NAV.length - 1;
      const lock = spyLockRef.current;
      if (lock) {
        // Hold the clicked highlight until the spy's own rule would pick the
        // same section; mid-flight geometry disagrees in either direction.
        if (performance.now() > lock.until || next === lock.index) {
          if (spyTimerRef.current !== null) { clearTimeout(spyTimerRef.current); spyTimerRef.current = null; }
          spyLockRef.current = null;
        } else {
          return;
        }
      }
      setActiveNav(next);
    };
    spySyncRef.current = sync;
    sync();
    // Manual scrolling cancels the lock so the spy follows the user again.
    // Only keys that scroll the document count; modifier presses and typing
    // in controls must not interrupt a running navigation.
    const SCROLL_KEYS = new Set(["PageUp", "PageDown", "Home", "End", "ArrowUp", "ArrowDown", " ", "Spacebar"]);
    const cancelSpyLock = () => {
      if (!spyLockRef.current) return;
      clearSpyLock();
      sync();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || !SCROLL_KEYS.has(e.key)) return;
      const target = e.target as HTMLElement | null;
      if (target && (target.isContentEditable || target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT")) return;
      if (target?.tagName === "BUTTON" && (e.key === " " || e.key === "Spacebar")) return;
      cancelSpyLock();
    };
    const onScroll = () => { if (!raf) raf = requestAnimationFrame(() => { raf = 0; sync(); }); };
    window.addEventListener("scroll", onScroll, { passive: true }); window.addEventListener("resize", onScroll);
    window.addEventListener("wheel", cancelSpyLock, { passive: true });
    window.addEventListener("touchstart", cancelSpyLock, { passive: true });
    window.addEventListener("keydown", onKeyDown);
    return () => { mq.removeEventListener("change", syncMq); window.removeEventListener("scroll", onScroll); window.removeEventListener("resize", onScroll); window.removeEventListener("wheel", cancelSpyLock); window.removeEventListener("touchstart", cancelSpyLock); window.removeEventListener("keydown", onKeyDown); clearSpyLock(); cancelAnimationFrame(raf); };
  }, []);

  const series = SERIES[seriesIdx], curStep = STEPS[step], codeTab = CODE_TABS[codeIdx];

  return (
    <div className="min-h-screen bg-[#06080B] text-[#F4F7FA]">
      <header className={`fixed inset-x-0 top-0 z-50 border-b transition-[background-color,border-color,backdrop-filter] duration-200 ${scrolled ? "border-white/[0.09] bg-[#06080B]/84 backdrop-blur-xl" : "border-white/[0.06] bg-[#06080B]/35 backdrop-blur-md"}`}>
        <div className="wrap flex h-[68px] items-center justify-between gap-3">
          <a href="/" aria-label="shrunk home" className="inline-flex shrink-0 items-center gap-2.5 text-[#F4F7FA] no-underline"><img src="/logo.svg" alt="" width={26} height={26} /><span className="hidden font-display text-[19px] font-semibold tracking-[-0.02em] sm:inline">shrunk</span></a>
          <div className="flex min-w-0 flex-1 justify-end sm:justify-center"><GooeyNav label="Primary" size={compactNav ? "xs" : "sm"} items={NAV.map((s) => ({ label: s.label, href: `#${s.id}` }))} value={activeNav} onChange={(i) => { setActiveNav(i); armSpyLock(i); }} /></div>
          <a href="https://github.com/shrunk-db/shrunk" target="_blank" rel="noopener noreferrer" className="hidden shrink-0 items-center gap-1.5 rounded-lg border border-white/12 bg-white/[0.04] px-3 py-1.5 text-[13px] font-medium text-[#E8EEF4] hover:border-[#3EE6B5]/40 hover:text-white md:inline-flex">GitHub <ArrowUpRight className="size-3.5 text-[#8E9BA9]" aria-hidden /></a>
        </div>
      </header>

      <main>
        <section className="relative flex min-h-[760px] flex-col justify-between overflow-hidden pt-[68px]">
          <video ref={sunRef} className="hero-sun" loop muted playsInline onPlay={() => setSunPlaying(true)} onPause={() => setSunPlaying(false)} preload="auto" poster="/solar-131-poster.jpg" aria-hidden width={1024} height={1024}>
            <source src="/solar-131-av1.mp4" type='video/mp4; codecs="av01.0.08M.08"' /><source src="/solar-131-hevc.mp4" type='video/mp4; codecs="hvc1"' /><source src="/solar-131-h264.mp4" type="video/mp4" />
          </video>
          <div className="hero-scrim" aria-hidden />
          <div className="wrap relative z-10 grid w-full flex-1 items-center gap-10 py-12 lg:grid-cols-12 lg:gap-12 lg:pt-16">
            <div className="lg:col-span-7">
              <p className="mb-4 font-mono text-xs tracking-wide text-[#3EE6B5]">Local Rust time-series engine · single-file storage</p>
              <h1 className="font-display text-4xl leading-[1.04] font-semibold tracking-[-0.035em] text-white sm:text-5xl lg:text-[56px]" style={{ textWrap: "balance" }}>Store <span className="whitespace-nowrap">time-stamped</span> numbers in compressed blocks</h1>
              <p className="mt-5 max-w-[52ch] text-[17px] leading-[1.6] text-[#CFD9E3]">shrunk is a local Rust database for time series (numbers recorded with timestamps). It packs readings into blocks of 1,024, tests applicable codecs (compression methods) to keep the smallest output, and writes a 58-byte header beside each block so most blocks stay compressed during queries.</p>
              <div className="mt-8 flex flex-wrap items-center gap-3">
                <a href="https://github.com/shrunk-db/shrunk" target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-2 rounded-lg bg-[#3EE6B5] px-5 py-3 text-[15px] font-semibold text-[#041410] hover:bg-[#5CF0C5]">View source on GitHub <ArrowRight className="size-4" aria-hidden /></a>
                <a href="#live" className="inline-flex items-center gap-2 rounded-lg border border-white/18 bg-[#0A1016]/65 px-5 py-3 text-[15px] font-medium text-[#EEF3F8] backdrop-blur-md hover:border-white/35">See live NOAA feed <ArrowDown className="size-4" aria-hidden /></a>
              </div>
              <div className="mt-8 flex flex-wrap items-center gap-3 font-mono text-[11.5px] text-[#8E9BA9]">
                <span>NASA / SDO AIA 131 Å, extreme UV</span><span aria-hidden className="text-white/25">·</span>
                <button type="button" onClick={() => { const s = sunRef.current; if (s) s.paused ? void s.play().catch(() => {}) : s.pause(); }} className="inline-flex cursor-pointer items-center gap-1.5 text-[#D2DCE6] hover:text-[#3EE6B5]">
                  {sunPlaying ? <><Pause className="size-3" aria-hidden /> Pause video</> : <><Play className="size-3" aria-hidden /> Play video</>}
                </button>
              </div>
            </div>
            <div className="lg:col-span-5">
              <div className="mb-3 flex items-center justify-between gap-2"><span className="font-mono text-[11px] text-[#8E9BA9]">Inspect demo series</span><GooeyNav label="Inspect demo series" size="xs" items={SERIES.map((s) => s.key)} value={seriesIdx} onChange={setSeriesIdx} /></div>
              <aside aria-label="Example sealed block header" className="panel overflow-hidden rounded-2xl backdrop-blur-xl">
                <div className="flex items-center justify-between gap-3 border-b border-white/[0.08] bg-white/[0.025] px-5 py-3.5"><span className="truncate font-mono text-xs text-[#EAF1F7]">{series.block}</span><span className="inline-flex shrink-0 items-center gap-1.5 font-mono text-xs text-[#3EE6B5]"><span className="size-1.5 rounded-full bg-[#3EE6B5]" />Sealed</span></div>
                <dl className="divide-y divide-dashed divide-white/[0.08] px-5 py-1.5 font-mono text-[12.5px]">
                  {[["t_min .. t_max", "14:00:00 .. 14:17:03"], ["count", "1,024"], ["v_min .. v_max", series.range], ["sum", series.sum], ["codec", series.codec]].map(([k, v]) => (
                    <div key={k} className="flex justify-between py-2"><dt className="text-[#8E9BA9]">{k}</dt><dd className={k === "codec" ? "text-[#3EE6B5]" : "text-[#EAF1F7] tabular-nums"}>{v}</dd></div>
                  ))}
                </dl>
                <div className="border-t border-white/[0.08] bg-white/[0.02] px-5 py-4">
                  <div className="flex items-baseline justify-between"><span className="text-xs text-[#9BA7B4]">Compression ratio</span><span className="font-mono text-xl font-medium text-[#3EE6B5]"><AnimatedCounter value={series.ratio} decimals={1} suffix="x" /></span></div>
                  <div className="mt-3 space-y-2"><div className="flex justify-between font-mono text-[11px] text-[#8E9BA9]"><span>Raw 3.1 MiB</span><span className="text-[#EAF1F7]">Stored {series.stored}</span></div><div className="h-2 overflow-hidden rounded-full bg-white/[0.09]"><div className="h-full rounded-full bg-[#3EE6B5] transition-[width] duration-500 ease-out" style={{ width: `${series.pct}%` }} /></div></div>
                  <p className="mt-2.5 text-xs text-[#7F8E9F]">{series.note}</p>
                </div>
              </aside>
            </div>
          </div>
          <div className="relative z-10 border-t border-white/[0.08] bg-[#06080B]/75 backdrop-blur-md">
            <div className="wrap grid grid-cols-1 gap-4 py-5 font-mono text-sm sm:grid-cols-3">
              <div className="flex items-baseline gap-2.5"><AnimatedCounter value={6.5} decimals={1} suffix="x" className="text-lg font-medium text-[#3EE6B5]" /><span className="text-[#B8C4D0]">smaller file on <code className="text-[#EAF1F7]">shrunk demo</code></span></div>
              <div className="flex items-baseline gap-2.5"><AnimatedCounter value={2} suffix=" / 196" className="text-lg font-medium text-[#3EE6B5]" /><span className="text-[#B8C4D0]">blocks decoded on 300s query</span></div>
              <div className="flex items-baseline gap-2.5"><AnimatedCounter value={58} suffix=" B" className="text-lg font-medium text-[#3EE6B5]" /><span className="text-[#B8C4D0]">header per 1,024 readings</span></div>
            </div>
          </div>
        </section>

        <LiveDemo />

        <Section id="pipeline" title="How shrunk seals and skips blocks" desc="Step through the write and query path using the player below, or click any stage to inspect what stays on disk."
          right={<StepPlayer steps={STEPS.map((s) => s.label)} value={step} onValueChange={setStep} playing={playing} onPlayingChange={setPlaying} />}>
          <div className="grid gap-6 lg:grid-cols-12">
            <div className="flex flex-col gap-3 lg:col-span-5">
              {STEPS.map((item, i) => (
                <button key={item.label} type="button" onClick={() => { setStep(i); setPlaying(false); }} aria-current={i === step ? "step" : undefined}
                  className={`w-full cursor-pointer rounded-xl border px-4 py-3.5 text-left transition-colors ${i === step ? "border-[#3EE6B5]/40 bg-[#101A21]" : "border-white/[0.07] bg-white/[0.015] hover:border-white/15"}`}>
                  <div className="flex items-center gap-3"><span className={`font-mono text-xs tabular-nums ${i === step ? "text-[#3EE6B5]" : "text-[#6D7B8A]"}`}>0{i + 1}</span><span className={`text-[15px] font-medium ${i === step ? "text-[#F4F7FA]" : "text-[#A7B4C2]"}`}>{item.label}</span></div>
                  {i === step && <p className="mt-2 pl-7 text-[14px] leading-relaxed text-[#9BA7B4]">{item.body}</p>}
                </button>
              ))}
            </div>
            <div className="panel flex flex-col justify-between rounded-2xl p-5 sm:p-6 lg:col-span-7">
              <div className="flex flex-col gap-3 border-b border-white/[0.08] pb-4 sm:flex-row sm:items-start sm:justify-between sm:gap-6">
                <div className="min-w-0 flex-1"><p className="font-mono text-xs text-[#3EE6B5]">Stage 0{step + 1} of 04</p><h3 className="mt-1 font-display text-xl font-semibold tracking-[-0.02em] text-[#F4F7FA]">{curStep.title}</h3></div>
                <div className="shrink-0 sm:text-right"><p className="font-mono text-[11px] text-[#7F8E9F]">{curStep.metric}</p><p className="mt-0.5 font-mono text-2xl font-medium text-[#3EE6B5]"><AnimatedCounter value={step === 3 && queryMode === "avg" ? 196 : curStep.val} suffix={curStep.suffix} /></p></div>
              </div>
              <div className="my-6 flex min-h-[216px] flex-col justify-center">
                <AnimatePresence mode="wait" initial={false}>
                  <motion.div key={step} initial={reduced ? { opacity: 0 } : { opacity: 0, y: 8 }} animate={{ opacity: 1, y: 0 }} exit={reduced ? { opacity: 0 } : { opacity: 0, y: -8 }} transition={{ duration: 0.2 }}>
                    {step === 0 && (
                      <div className="space-y-4">
                        <div className="flex justify-between font-mono text-xs text-[#8E9BA9]"><span>Active block buffer (1,024 slots)</span><span className="text-[#3EE6B5]">100% full, ready to seal</span></div>
                        <div className="grid grid-cols-16 gap-1.5">{Array.from({ length: 64 }, (_, i) => <span key={i} className="h-3.5 rounded-[3px] bg-[#3EE6B5]/80" style={{ opacity: 0.35 + ((i % 8) / 10) * 0.65 }} />)}</div>
                        <div className="flex flex-wrap justify-between gap-2 rounded-xl border border-white/[0.08] bg-white/[0.02] px-4 py-3 font-mono text-xs text-[#9BA7B4]"><span>WAL durability: fsync per batch</span><span className="text-[#EAF1F7]">16 B x 1,024 = 16,384 B raw</span></div>
                      </div>
                    )}
                    {step === 1 && (
                      <div className="space-y-3.5">
                        {CODEC_RACE.map(([name, bytes, pct]) => (
                          <div key={name} className="space-y-1.5">
                            <div className="flex justify-between font-mono text-xs"><span className={name === "gorilla-rle" ? "font-medium text-[#3EE6B5]" : "text-[#9BA7B4]"}>{name}{name === "gorilla-rle" ? " (selected)" : ""}</span><span className="text-[#D2DCE6] tabular-nums">{bytes.toLocaleString("en-US")} B</span></div>
                            <div className="h-2.5 overflow-hidden rounded-full bg-white/[0.07]"><motion.div initial={{ width: 0 }} animate={{ width: `${pct}%` }} transition={reduced ? { duration: 0 } : { duration: 0.5 }} className={`h-full rounded-full ${name === "gorilla-rle" ? "bg-[#3EE6B5]" : "bg-white/25"}`} /></div>
                          </div>
                        ))}
                      </div>
                    )}
                    {step === 2 && (
                      <div className="grid gap-3 sm:grid-cols-12">
                        <div className="rounded-xl border border-[#3EE6B5]/40 bg-[#3EE6B5]/[0.08] p-4 sm:col-span-5"><p className="font-mono text-xs text-[#3EE6B5]">58-byte block header</p><dl className="mt-3 space-y-1.5 font-mono text-xs">{[["t_min..t_max", "16 B"], ["v_min..v_max", "16 B"], ["count + sum", "12 B"], ["codec + len + crc", "14 B"]].map(([k, v]) => <div key={k} className="flex justify-between"><dt className="text-[#8E9BA9]">{k}</dt><dd className="text-[#F4F7FA]">{v}</dd></div>)}</dl></div>
                        <div className="flex flex-col justify-between rounded-xl border border-white/10 bg-white/[0.025] p-4 sm:col-span-7"><div><p className="font-mono text-xs text-[#9BA7B4]">Immutable compressed payload</p><p className="mt-2 text-sm text-[#C7D2DE]">Stored right next to its header and checked by its own CRC-32 checksum. Queries never touch these bytes unless the header overlaps.</p></div><div className="mt-4 flex justify-between border-t border-white/[0.08] pt-3 font-mono text-xs text-[#8E9BA9]"><span>Payload: 2,418 B</span><span className="text-[#3EE6B5]">CRC-32 verified</span></div></div>
                      </div>
                    )}
                    {step === 3 && (
                      <div className="space-y-4">
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <span className="font-mono text-xs text-[#9BA7B4]">{queryMode === "window" ? "Query: cpu.load over 300s (2 decoded, 194 skipped)" : "Query: avg(cpu.load) over all 200,000 points (0 decoded)"}</span>
                          <div className="inline-flex rounded-lg border border-white/10 bg-[#0A0F14] p-0.5 font-mono text-[11px]">
                            {(["window", "avg"] as const).map((m) => <button key={m} type="button" onClick={() => setQueryMode(m)} className={`cursor-pointer rounded-md px-2.5 py-1 ${queryMode === m ? "bg-[#3EE6B5] font-medium text-[#041410]" : "text-[#8E9BA9] hover:text-white"}`}>{m === "window" ? "300s range" : "full avg()"}</button>)}
                          </div>
                        </div>
                        <div className="grid grid-cols-14 gap-1 sm:grid-cols-28" aria-label="196 sealed blocks map">
                          {BLOCKS.map((i) => <span key={i} className={`h-2.5 rounded-[2px] transition-colors duration-300 ${queryMode === "window" && (i === 142 || i === 143) ? "bg-[#3EE6B5] shadow-[0_0_10px_rgba(62,230,181,0.6)]" : queryMode === "avg" ? "bg-[#3EE6B5]/35" : "bg-white/[0.1]"}`} />)}
                        </div>
                        <div className="flex flex-wrap gap-x-5 gap-y-1.5 font-mono text-[11px] text-[#8E9BA9]">
                          <span className="inline-flex items-center gap-2"><span className="size-2.5 rounded-[2px] bg-[#3EE6B5]" />{queryMode === "window" ? "2 blocks decoded" : "0 blocks decoded"}</span>
                          <span className="inline-flex items-center gap-2"><span className={`size-2.5 rounded-[2px] ${queryMode === "avg" ? "bg-[#3EE6B5]/35" : "bg-white/[0.12]"}`} />{queryMode === "window" ? "194 blocks skipped via binary search" : "196 headers summed directly"}</span>
                        </div>
                      </div>
                    )}
                  </motion.div>
                </AnimatePresence>
              </div>
              <div className="flex flex-wrap justify-between gap-2 border-t border-white/[0.08] pt-3.5 font-mono text-xs text-[#7F8E9F]"><span>{step === 3 && queryMode === "avg" ? "196 of 196 blocks answered from header sum + count" : curStep.foot}</span><span>200,000 points = 196 sealed blocks</span></div>
            </div>
          </div>
        </Section>

        <Section id="headers" title="What goes into a 58-byte header" desc="After 1,024 readings, shrunk seals the block and writes a fixed 58-byte header beside the compressed payload. Because sealed blocks never change, shrunk reads these fields directly instead of unpacking the payload.">
          <div className="panel rounded-2xl p-5 sm:p-6">
            <div className="mb-3 flex flex-wrap justify-between gap-2 font-mono text-xs text-[#8E9BA9]"><span>Proportional byte layout (click a segment to inspect)</span><span className="text-[#3EE6B5]">58 B total · 0.45 bits/reading</span></div>
            <div className="flex h-10 w-full gap-1 overflow-hidden rounded-lg">
              {HEADERS.map(([key, , bytes, tone], i) => (
                <button key={key} type="button" aria-label={`${bytes}B ${key}`} aria-pressed={fieldIdx === i} onClick={() => setFieldIdx(i)} style={{ width: `${(bytes / 58) * 100}%`, backgroundColor: tone }} title={`${key} (${bytes} B)`}
                  className={`flex cursor-pointer items-center justify-center font-mono text-[11px] font-medium text-[#041410] transition-opacity ${fieldIdx !== i ? "opacity-45 hover:opacity-80" : "opacity-100"}`}>{bytes >= 4 ? `${bytes}B` : ""}</button>
              ))}
            </div>
            <div className="mt-6 divide-y divide-white/[0.07]" role="table" aria-label="Block header fields">
              <div className="grid grid-cols-12 gap-3 pb-2.5 font-mono text-xs text-[#7F8E9F]" role="row"><span className="col-span-4 sm:col-span-3" role="columnheader">Field</span><span className="col-span-6 sm:col-span-7" role="columnheader">What it stores</span><span className="col-span-2 text-right" role="columnheader">Size</span></div>
              {HEADERS.map(([key, desc, bytes, tone], i) => (
                <div key={key} role="row" onMouseEnter={() => setFieldIdx(i)}
                  className={`relative grid grid-cols-12 items-baseline gap-3 rounded-lg px-2 py-3 transition-colors has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-offset-2 has-[:focus-visible]:outline-[#3EE6B5] ${fieldIdx === i ? "bg-white/[0.04]" : "hover:bg-white/[0.02]"}`}>
                  <span className="col-span-4 sm:col-span-3" role="cell">
                    <button type="button" aria-pressed={fieldIdx === i} onClick={() => setFieldIdx(i)}
                      className="flex w-full cursor-pointer items-center gap-2 text-left font-mono text-[13px] text-[#F4F7FA] after:absolute after:inset-0 focus-visible:outline-none">
                      <span className="size-2 shrink-0 rounded-full" style={{ backgroundColor: tone }} />
                      <span className="wrap-anywhere">{key}</span>
                    </button>
                  </span>
                  <span className="col-span-6 text-[14.5px] text-[#9BA7B4] sm:col-span-7" role="cell">{desc}</span>
                  <span className="col-span-2 text-right font-mono text-xs text-[#D2DCE6] tabular-nums" role="cell">{bytes} B</span>
                </div>
              ))}
            </div>
          </div>
        </Section>

        <Section id="codecs" title="Choosing the smallest of seven codecs" desc="shrunk evaluates every codec that fits a block and stores the smallest output. Steady counters and flat setpoints shrink far more than noisy floating-point metrics.">
          <div className="panel overflow-hidden rounded-2xl"><div role="region" aria-label="Codec comparison" tabIndex={0} className="overflow-x-auto focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[#3EE6B5]"><table className="w-full border-collapse text-left">
            <thead><tr className="border-b border-white/[0.08] bg-white/[0.02] font-mono text-xs text-[#7F8E9F]"><th className="px-2 sm:px-5 py-3.5 font-medium">Series</th><th className="px-2 sm:px-4 py-3.5 font-medium">Codec picked</th><th className="hidden px-4 py-3.5 text-right font-medium md:table-cell">Points</th><th className="px-2 sm:px-4 py-3.5 text-right font-medium">Stored</th><th className="px-2 sm:px-5 py-3.5 text-right font-medium">Ratio</th></tr></thead>
            <tbody className="divide-y divide-white/[0.07]">
              {CODECS.map(([s, c, pts, stored, ratio]) => <tr key={s} className="hover:bg-white/[0.02]"><td className="px-2 sm:px-5 py-4 font-mono text-xs sm:text-sm text-[#F4F7FA]">{s}</td><td className="min-w-28 px-2 sm:px-4 py-4 font-mono text-xs text-[#9BA7B4]">{c}</td><td className="hidden px-4 py-4 text-right font-mono text-xs text-[#9BA7B4] tabular-nums md:table-cell">{pts}</td><td className="px-2 sm:px-4 py-4 text-right font-mono text-sm text-[#D6E0EA] tabular-nums">{stored}</td><td className="px-2 sm:px-5 py-4 text-right font-mono text-sm font-medium text-[#3EE6B5] tabular-nums">{ratio}</td></tr>)}
              <tr className="bg-[#3EE6B5]/[0.05]"><td className="px-2 sm:px-5 py-4 text-sm font-semibold text-white">Total (9.2 MiB raw)</td><td className="px-2 sm:px-4 py-4 text-xs text-[#9BA7B4]">Best codec per block</td><td className="hidden px-4 py-4 text-right font-mono text-xs text-[#D6E0EA] tabular-nums md:table-cell">600,000</td><td className="px-2 sm:px-4 py-4 text-right font-mono text-sm font-semibold text-white tabular-nums">1.4 MiB</td><td className="px-2 sm:px-5 py-4 text-right font-mono text-sm font-semibold text-[#3EE6B5] tabular-nums">6.5x</td></tr>
            </tbody>
          </table></div></div>
          <p className="mt-4 text-[13.5px] text-[#7F8E9F]">Measured on generated data with a release build of <code className="font-mono text-[#D2DCE6]">shrunk demo</code>.</p>
        </Section>

        <Section id="build" split title="Build and run in seconds" desc="shrunk compiles to a single Rust library and command-line binary with no external runtime dependencies. Run the built-in demo to reproduce every number on this page."
          extra={<div className="mt-7 flex flex-wrap gap-x-6 gap-y-2.5 text-sm">{DOC_LINKS.map(([l, h]) => <a key={l} href={h} target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-1 text-[#D6E0EA] underline decoration-white/25 underline-offset-4 hover:text-[#3EE6B5] hover:decoration-[#3EE6B5]">{l} <ArrowUpRight className="size-3.5" aria-hidden /></a>)}</div>}>
          <div className="space-y-3.5">
            <GooeyNav label="Quick start examples" size="sm" items={CODE_TABS.map((t) => t.label)} value={codeIdx} onChange={setCodeIdx} />
            <CodeBlock key={codeTab.file} code={codeTab.code} language={codeTab.lang} filename={codeTab.file} highlightLines={codeTab.hl} />
          </div>
        </Section>

        <Section id="faq" split className="pb-28 sm:pb-32" title="Common questions" desc="Click any question to read how the storage layout, crash recovery, and query engine behave under real workloads.">
          <Faq items={FAQ_ITEMS} defaultId="why-1024" />
        </Section>
      </main>

      <footer className="border-t border-white/[0.08] bg-[#05070A] py-10 pb-24 text-sm text-[#7F8E9F]">
        <div className="wrap flex flex-wrap items-center justify-between gap-4">
          <div className="flex items-center gap-2.5"><img src="/logo.svg" alt="" width={20} height={20} /><span>shrunk is released under the MIT License.</span></div>
          <nav aria-label="Footer" className="flex items-center gap-6">{[["GitHub", "https://github.com/shrunk-db/shrunk"], ["Docs", "https://github.com/shrunk-db/shrunk/tree/main/docs"], ["License", "https://github.com/shrunk-db/shrunk/blob/main/LICENSE"]].map(([l, h]) => <a key={l} href={h} target="_blank" rel="noopener noreferrer" className="text-[#A5B4C3] hover:text-white">{l}</a>)}</nav>
        </div>
      </footer>

      <ScrollProgress sections={NAV} activeId={NAV[activeNav]?.id ?? NAV[0].id} onNavigate={(i) => { setActiveNav(i); armSpyLock(i); }} />
    </div>
  );
}
