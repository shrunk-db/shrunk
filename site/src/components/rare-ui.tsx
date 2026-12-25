import { Fragment, useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Check, Copy, Pause, Play } from "lucide-react";
import { animate, AnimatePresence, motion, useMotionValue, useReducedMotion, useScroll, useSpring, useTransform } from "motion/react";
import { Highlight, type PrismTheme } from "prism-react-renderer";

const ACCENT = "#3EE6B5";
const SPRING = { type: "spring", stiffness: 200, damping: 28, mass: 1 } as const;
const SIZES = { xs: ["px-2 py-1.5 text-[11px]", 8, 8], sm: ["px-3.5 py-2 text-[13px]", 10, 12] } as const;
const FACES = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
const MASK = "linear-gradient(to bottom, transparent 0%, #000 22%, #000 78%, transparent 100%)";

export function Section({ id, title, desc, right, split, extra, className = "", children }: {
  id: string; title: string; desc: string; right?: ReactNode; split?: boolean; extra?: ReactNode; className?: string; children: ReactNode;
}) {
  return (
    <section id={id} aria-labelledby={`${id}-t`} className={`sheet ${className}`}>
      <div className={split ? "wrap grid gap-10 lg:grid-cols-12 lg:items-start" : "wrap"}>
        {split ? (
          <>
            <div className="lg:col-span-5"><h2 id={`${id}-t`} className="h2">{title}</h2><p className="sub mt-4">{desc}</p>{extra}</div>
            <div className="lg:col-span-7">{children}</div>
          </>
        ) : (
          <>
            <div className={right ? "mb-10 flex flex-col gap-6 lg:flex-row lg:items-end lg:justify-between" : "mb-10 grid gap-5 lg:grid-cols-12 lg:items-end"}>
              <div className={right ? "max-w-xl" : "lg:col-span-6"}><h2 id={`${id}-t`} className="h2">{title}</h2>{right && <p className="sub mt-3">{desc}</p>}</div>
              {right ?? <p className="sub lg:col-span-6">{desc}</p>}
            </div>
            {children}
          </>
        )}
      </div>
    </section>
  );
}

/* Rare UI: GooeyNav */
function GooeySeg({ gap, span, seam, lFill, rFill, reduced, radii, active, children }: {
  gap: number; span: number; seam: boolean; lFill: string; rFill: string; reduced: boolean; radii: Record<string, number>; active: boolean; children: ReactNode;
}) {
  const marginLeft = useSpring(gap, SPRING);
  const gid = `gn-${useId().replace(/:/g, "")}`;
  useEffect(() => { reduced ? marginLeft.jump(gap) : marginLeft.set(gap); }, [gap, marginLeft, reduced]);
  const d = useTransform(marginLeft, (g) => {
    const w = 100 * (1 - g / (span * 0.22));
    if (!Number.isFinite(g) || g <= 0 || w <= 0) return "";
    const s = span - g, m = s + g / 2;
    return `M${s} 0 Q${m} ${100 - w} ${span} 0 L${span} 100 Q${m} ${w} ${s} 100 Z`;
  });
  return (
    <motion.li className="relative bg-[#171D24]" style={{ marginLeft, backgroundColor: active ? ACCENT : undefined }} initial={false} animate={radii} transition={reduced ? { duration: 0 } : SPRING}>
      {seam && (
        <svg aria-hidden width={span} viewBox={`0 0 ${span} 100`} preserveAspectRatio="none" className="pointer-events-none absolute top-0 right-full h-full text-[#171D24]">
          <defs><linearGradient id={gid} x1="0" x2="1"><stop offset="0" stopColor={lFill} /><stop offset="1" stopColor={rFill} /></linearGradient></defs>
          <motion.path d={d} fill={`url(#${gid})`} />
        </svg>
      )}
      {children}
    </motion.li>
  );
}

export function GooeyNav({ items, value, onChange, size = "sm", label }: {
  items: Array<string | { label: string; href?: string }>; value: number; onChange: (i: number) => void; size?: keyof typeof SIZES; label: string;
}) {
  const reduced = useReducedMotion() ?? false;
  const [cls, r, span] = SIZES[size];
  const open = (s: number) => s === 0 || s === items.length || s - 1 === value || s === value;
  const fill = (i: number) => (i === value ? ACCENT : "currentColor");
  return (
    <nav aria-label={label} className="inline-block max-w-full overflow-x-auto no-scrollbar">
      <ul className="flex items-center">
        {items.map((raw, i) => {
          const item = typeof raw === "string" ? { label: raw } : raw;
          const active = i === value;
          const props = { "aria-current": active ? (item.href ? ("location" as const) : true) : undefined, onClick: () => onChange(i), style: active ? { color: "#041410" } : undefined, className: `flex cursor-pointer items-center whitespace-nowrap leading-4 font-medium ${cls} ${active ? "" : "text-[#9AA6B4] hover:text-[#E8EEF4]"}` };
          return (
            <GooeySeg key={item.label} gap={i === 0 ? 0 : open(i) ? span : -1} span={span} seam={i > 0} lFill={fill(i - 1)} rFill={fill(i)} reduced={reduced} active={active}
              radii={{ borderTopLeftRadius: open(i) ? r : 0, borderBottomLeftRadius: open(i) ? r : 0, borderTopRightRadius: open(i + 1) ? r : 0, borderBottomRightRadius: open(i + 1) ? r : 0 }}>
              {item.href ? <a href={item.href} {...props}>{item.label}</a> : <button type="button" {...props}>{item.label}</button>}
            </GooeySeg>
          );
        })}
      </ul>
    </nav>
  );
}

/* Rare UI: AnimatedCounter */
function Digit({ d, reduced }: { d: number; reduced: boolean }) {
  const pos = useMotionValue(d);
  useEffect(() => { if (reduced) { pos.set(d); return; } const c = animate(pos, d, { type: "spring", visualDuration: 0.55, bounce: 0.16 }); return () => c.stop(); }, [d, reduced, pos]);
  return (
    <span className="relative inline-grid overflow-hidden" style={{ height: "1.45em", lineHeight: 1.45, maskImage: MASK, WebkitMaskImage: MASK }}>
      <span aria-hidden className="invisible [grid-area:1/1]">8</span>
      <motion.span style={{ y: useTransform(pos, (p) => `${-p * 10}%`) }} className="absolute inset-x-0 top-0">
        {FACES.map((f) => <span key={f} className="flex items-center justify-center" style={{ height: "1.45em" }}>{f}</span>)}
      </motion.span>
    </span>
  );
}

export function AnimatedCounter({ value, decimals = 0, suffix, className = "" }: { value: number; decimals?: number; suffix?: string; className?: string }) {
  const reduced = useReducedMotion() ?? false;
  const text = new Intl.NumberFormat("en-US", { minimumFractionDigits: decimals, maximumFractionDigits: decimals }).format(Number.isFinite(value) ? value : 0);
  return (
    <span className={`inline-flex items-center tabular-nums ${className}`}>
      <span className="sr-only">{text}{suffix}</span>
      <span aria-hidden className="inline-flex select-none items-center">
        {[...text].map((ch, i) => ch >= "0" && ch <= "9" ? <Digit key={text.length - i} d={Number(ch)} reduced={reduced} /> : <span key={`m-${i}`}>{ch}</span>)}
      </span>
      {suffix && <span className="whitespace-pre">{suffix}</span>}
    </span>
  );
}

/* Rare UI: StepPlayer */
export function StepPlayer({ steps, value, onValueChange, playing, onPlayingChange }: {
  steps: string[]; value: number; onValueChange: (i: number) => void; playing: boolean; onPlayingChange: (p: boolean) => void;
}) {
  const reduced = useReducedMotion() ?? false;
  const progress = useMotionValue(0);
  const fillWidth = useTransform(progress, (p) => `${p * 100}%`);
  useEffect(() => {
    if (!playing) return;
    let raf = 0;
    const start = performance.now() - progress.get() * 4200;
    const tick = (now: number) => {
      const t = Math.min(1, (now - start) / 4200);
      progress.set(t);
      if (t < 1) raf = requestAnimationFrame(tick);
      else { progress.set(0); onValueChange((value + 1) % steps.length); }
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [playing, value, steps.length, onValueChange, progress]);

  return (
    <div className="inline-flex items-center gap-2">
      <motion.button type="button" onClick={() => onPlayingChange(!playing)} aria-label={playing ? "Pause" : "Play"} whileTap={reduced ? undefined : { scale: 0.9 }}
        className="flex size-11 cursor-pointer items-center justify-center rounded-full border border-white/10 bg-[#141B23] text-[#EAF1F7] hover:border-[#3EE6B5]/40 hover:text-[#3EE6B5]">
        {playing ? <Pause className="size-4" /> : <Play className="size-4 translate-x-[1px]" />}
      </motion.button>
      <div role="group" aria-label={`Step ${value + 1} of ${steps.length}`} className="flex h-11 items-center gap-2 rounded-full border border-white/10 bg-[#141B23] px-4">
        {steps.map((lbl, i) => (
          <motion.button key={lbl} type="button" aria-label={lbl} aria-current={i === value ? "step" : undefined}
            onClick={() => { progress.set(0); onValueChange(i); onPlayingChange(true); }}
            animate={{ width: i === value ? 40 : 6 }} transition={reduced ? { duration: 0 } : { type: "spring", duration: 0.4, bounce: 0.14 }}
            className={`relative h-1.5 cursor-pointer overflow-hidden rounded-full ${i < value ? "bg-[#3EE6B5]" : "bg-white/20"}`}>
            {i === value && <motion.span style={{ width: fillWidth }} className="absolute inset-y-0 left-0 rounded-full bg-[#3EE6B5]" />}
          </motion.button>
        ))}
      </div>
    </div>
  );
}

/* Rare UI: CodeBlock */
const THEME: PrismTheme = {
  plain: { color: "#EAF1F7", backgroundColor: "transparent" },
  styles: [
    { types: ["comment"], style: { color: "#708596", fontStyle: "italic" } }, { types: ["keyword", "builtin"], style: { color: ACCENT } },
    { types: ["string", "url"], style: { color: "#7FF0CD" } }, { types: ["function", "class-name"], style: { color: "#CBEFE4" } },
    { types: ["number", "constant"], style: { color: "#5DE4BE" } }, { types: ["punctuation", "operator"], style: { color: "#8BA3B5" } },
  ],
};

export function CodeBlock({ code, language, filename, highlightLines = [] }: { code: string; language: string; filename: string; highlightLines?: number[] }) {
  const [feedback, setFeedback] = useState("");
  const copied = feedback === "Copied";
  const attempt = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const hl = new Set(highlightLines);
  useEffect(() => () => {
    attempt.current++;
    clearTimeout(timer.current);
  }, []);
  const copy = async () => {
    const id = ++attempt.current;
    clearTimeout(timer.current);
    setFeedback("");
    let message = "Copied";
    try {
      await navigator.clipboard.writeText(code);
    } catch {
      message = "Copy failed";
    }
    if (id !== attempt.current) return;
    setFeedback(message);
    timer.current = setTimeout(() => setFeedback(""), 2400);
  };
  return (
    <div className="overflow-hidden rounded-2xl border border-white/[0.09] bg-[#0B1016] text-left">
      <div className="flex h-10 items-center justify-between border-b border-white/[0.08] bg-white/[0.025] px-3.5">
        <span className="font-mono text-xs text-white/60">{filename}</span>
        <span role="status" className="ml-auto mr-2 text-xs text-white/80">{feedback}</span>
        <button type="button" aria-label="Copy code"
          onClick={() => void copy()}
          className={`grid size-7 cursor-pointer place-items-center rounded-lg transition-colors ${copied ? "bg-[#3EE6B5]/15 text-[#3EE6B5]" : "text-white/45 hover:bg-white/[0.08] hover:text-white"}`}>
          {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
        </button>
      </div>
      <div role="region" aria-label={`${filename} code`} tabIndex={0} className="overflow-auto py-3.5">
        <Highlight code={code.trim()} language={language} theme={THEME}>
          {({ tokens, getLineProps, getTokenProps }) => (
            <pre className="w-max min-w-full font-mono text-[13px] leading-6">
              {tokens.map((line, i) => (
                <div key={i} {...getLineProps({ line })} className={`flex px-3.5 ${hl.has(i + 1) ? "bg-[#3EE6B5]/[0.09]" : ""}`}>
                  <span aria-hidden className="mr-4 w-4 shrink-0 select-none text-right text-white/55">{i + 1}</span>
                  <span className="pr-3.5">{line.map((t, k) => <span key={k} {...getTokenProps({ token: t })} />)}</span>
                </div>
              ))}
            </pre>
          )}
        </Highlight>
      </div>
    </div>
  );
}

/* Rare UI: Faq */
export function Faq({ items, defaultId }: { items: Array<{ id: string; q: string; a: string }>; defaultId: string }) {
  const [openId, setOpenId] = useState<string | null>(defaultId);
  const reduced = useReducedMotion() ?? false;
  const uid = useId();
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const btns = [...e.currentTarget.querySelectorAll<HTMLElement>("[data-q]")];
    const i = btns.indexOf(e.target as HTMLElement);
    const next = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: btns.length - 1 }[e.key];
    if (i >= 0 && next !== undefined) { e.preventDefault(); btns[(next + btns.length) % btns.length]?.focus(); }
  };
  return (
    <div onKeyDown={onKeyDown} className="flex flex-col gap-3">
      {items.map(({ id, q, a }) => {
        const open = openId === id;
        return (
          <Fragment key={id}>
            <motion.button data-q id={`${uid}-${id}-q`} type="button" aria-expanded={open} aria-controls={open ? `${uid}-${id}-a` : undefined}
              onClick={() => setOpenId(open ? null : id)} layout="position" transition={reduced ? { duration: 0 } : { type: "spring", visualDuration: 0.35, bounce: 0.1 }}
              className={`max-w-[88%] cursor-pointer self-start rounded-[18px] rounded-bl-[6px] border px-4 py-3 text-left text-[15px] leading-[1.45] ${open ? "border-[#3EE6B5]/35 bg-[#151F28] text-white" : "border-white/10 bg-[#10161D] text-[#D7E0E8] hover:border-white/20 hover:text-white"}`}>
              {q}
            </motion.button>
            <AnimatePresence mode="popLayout" initial={false}>
              {open && (
                <motion.div key="a" layout="position" initial={reduced ? { opacity: 0 } : { opacity: 0, scale: 0.8, y: 10 }} animate={{ opacity: 1, scale: 1, y: 0 }} exit={{ opacity: 0, scale: 0.94, transition: { duration: 0.14 } }}
                  transition={reduced ? { duration: 0 } : { type: "spring", visualDuration: 0.38, bounce: 0.22 }} style={{ originX: 1, originY: 1 }} className="flex items-end justify-end gap-2.5">
                  <div id={`${uid}-${id}-a`} role="region" aria-labelledby={`${uid}-${id}-q`} className="max-w-[88%] rounded-[18px] rounded-br-[6px] bg-[#3EE6B5] px-4 py-3 text-[15px] leading-[1.5] text-[#041410]">{a}</div>
                  <span aria-hidden className="flex size-8 shrink-0 items-center justify-center rounded-full border border-white/12 bg-[#0E141B] p-1.5"><img src="/logo.svg" alt="" width={20} height={20} /></span>
                </motion.div>
              )}
            </AnimatePresence>
          </Fragment>
        );
      })}
    </div>
  );
}

/* Rare UI: ScrollProgress */
export function ScrollProgress({ sections, activeId, onNavigate }: { sections: Array<{ id: string; label: string }>; activeId: string; onNavigate?: (index: number) => void }) {
  const [open, setOpen] = useState(false);
  const [visible, setVisible] = useState(false);
  const reduced = useReducedMotion() ?? false;
  const root = useRef<HTMLDivElement>(null);
  const pathLength = useSpring(useScroll().scrollYProgress, { stiffness: 120, damping: 30, mass: 0.3 });

  useEffect(() => {
    const sync = () => setVisible(window.scrollY > 260);
    sync();
    window.addEventListener("scroll", sync, { passive: true });
    return () => window.removeEventListener("scroll", sync);
  }, []);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => { if (!root.current?.contains(e.target as Node)) setOpen(false); };
    const onKey = (e: globalThis.KeyboardEvent) => { if (e.key === "Escape") setOpen(false); };
    document.addEventListener("pointerdown", onDown); document.addEventListener("keydown", onKey);
    return () => { document.removeEventListener("pointerdown", onDown); document.removeEventListener("keydown", onKey); };
  }, [open]);

  return (
    <div ref={root} aria-hidden={!visible} className={`fixed right-5 bottom-5 z-40 hidden transition-[opacity,transform] duration-200 sm:block ${visible ? "translate-y-0 opacity-100" : "pointer-events-none translate-y-2 opacity-0"}`}>
      <motion.div layout transition={reduced ? { duration: 0 } : { type: "spring", duration: 0.38, bounce: 0.14 }}
        className="overflow-hidden border border-white/12 bg-[#0C1117]/92 shadow-[0_18px_42px_-12px_rgba(0,0,0,0.85)] backdrop-blur-xl" style={{ borderRadius: open ? 18 : 999 }}>
        {open ? (
          <ul className="flex flex-col p-1.5">
            {sections.map((s) => (
              <li key={s.id}>
                <button type="button" onClick={() => { setOpen(false); onNavigate?.(sections.indexOf(s)); document.getElementById(s.id)?.scrollIntoView({ behavior: reduced ? "auto" : "smooth" }); }}
                  className={`flex w-full cursor-pointer items-center gap-3 rounded-xl px-3.5 py-2 text-left text-[13px] font-medium ${s.id === activeId ? "bg-white/[0.08] text-white" : "text-[#8E9BA9] hover:text-white"}`}>
                  <span className={`size-1.5 rounded-full ${s.id === activeId ? "bg-[#3EE6B5]" : "bg-white/25"}`} />{s.label}
                </button>
              </li>
            ))}
          </ul>
        ) : (
          <button type="button" onClick={() => setOpen(true)} aria-label="Jump to section" className="flex cursor-pointer items-center gap-2.5 py-2 pl-2.5 pr-4 text-[13px] font-medium text-[#F2F6FA]">
            <svg viewBox="0 0 24 24" className="size-5 -rotate-90" aria-hidden>
              <circle cx="12" cy="12" r="10" fill="none" strokeWidth="2.5" className="stroke-white/15" />
              <motion.circle cx="12" cy="12" r="10" fill="none" strokeWidth="2.5" strokeLinecap="round" className="stroke-[#3EE6B5]" style={{ pathLength }} />
            </svg>
            <span>{sections.find((s) => s.id === activeId)?.label ?? sections[0]?.label}</span>
          </button>
        )}
      </motion.div>
    </div>
  );
}
