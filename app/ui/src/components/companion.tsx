import { useEffect, useState } from "react";
import { ArrowLeft, Brain, Blocks, Search, Trash2 } from "lucide-react";
import { api, errText, type Notebook, type Settings } from "@/lib/api";
import { Button } from "./ui/button";
import { Input, Textarea } from "./ui/input";
import { Switch } from "./ui/switch";

interface Props {
  settings: Settings;
  busy: boolean;
  onSave: (s: Settings) => Promise<void>;
  onReset: () => void;
}

const shortcuts = [
  ["files", "Files"], ["calculator", "Calculator"], ["task_manager", "Task Manager"],
  ["display", "Display"], ["sound", "Sound"], ["mute", "Mute"],
  ["play_pause", "Play / pause"], ["next_track", "Next track"], ["vscode", "VS Code"],
];

export function Companion(p: Props) {
  const [page, setPage] = useState<"memory" | "tools" | "mcp" | null>(null);
  const [book, setBook] = useState<Notebook>();
  const [message, setMessage] = useState("");
  const [query, setQuery] = useState("");
  const [pending, setPending] = useState(false);
  const [confirm, setConfirm] = useState(false);
  useEffect(() => {
    if (p.busy) setPage(null);
    if (page !== "memory" && !p.busy) api.memory().then(setBook).catch(e => setMessage(errText(e)));
  }, [p.busy, page]);
  useEffect(() => {
    if (page) document.getElementById("companion")?.parentElement?.parentElement?.scrollTo(0, 0);
  }, [page]);
  const open = (next: typeof page) => {
    setMessage("");
    setConfirm(false);
    setPage(next);
  };
  async function run(fn: () => Promise<void>, success: string) {
    setMessage("");
    setPending(true);
    try { await fn(); setMessage(success); }
    catch (e) { setMessage(errText(e)); }
    finally { setPending(false); }
  }
  if (!page) return (
    <div className="flex items-center justify-between border-t border-white/10 pt-2">
      <Button size="sm" disabled={p.busy || !book} onClick={() => open("memory")} className="min-w-0 shrink">
        <Brain size={15} /><span className="truncate">{book?.enabled ? book.project || "Memory on" : "Memory"}</span>
      </Button>
      <Button size="sm" disabled={p.busy} onClick={() => open("tools")}><Blocks size={15} />Tools</Button>
    </div>
  );
  const save = (next: Notebook) => run(async () => {
    next.notes = Object.fromEntries(Object.entries(next.notes).filter(([, value]) => value.trim()));
    await api.saveMemory(next);
    setBook(await api.memory());
    p.onReset();
    setConfirm(false);
  }, "Saved · conversation context reset");
  return (
    <section id="companion" className="flex flex-col gap-3 p-1 text-xs">
      <div className="flex items-center gap-2">
        <Button size="icon-sm" disabled={pending} aria-label="Back" onClick={() => open(page === "mcp" ? "tools" : null)}><ArrowLeft /></Button>
        <h2 className="text-sm font-medium">{{ memory: "Memory", tools: "Quick tools", mcp: "MCP server" }[page]}</h2>
      </div>
      {message && <p role="status" className="break-words text-accent">{message}</p>}
      {page === "memory" && book && <>
        <label className="flex items-center justify-between">Remember conversations
          <Switch checked={book.enabled} onCheckedChange={enabled => setBook({ ...book, enabled })} />
        </label>
        <p className="leading-5 text-muted-foreground">Encrypted for this Windows account. When on, preferences, notes and six recent project exchanges go to the model. Save to apply.</p>
        <Input aria-label="Personal preferences" placeholder="Personal preferences" maxLength={1000} value={book.personal}
          onChange={e => setBook({ ...book, personal: e.target.value })} />
        <datalist id="projects">{Object.keys(book.notes).map(project => <option value={project} key={project} />)}</datalist>
        <Input list="projects" aria-label="Active project" placeholder="Active project" maxLength={80} value={book.project}
          onChange={e => setBook({ ...book, project: e.target.value })} />
        <Textarea aria-label="Project notes" placeholder="Project notes" className="rounded-xl bg-white/5 p-3" value={book.notes[book.project.trim()] ?? ""}
          maxLength={1800} onChange={e => setBook({ ...book, notes: { ...book.notes, [book.project.trim()]: e.target.value } })} />
        <div className="flex justify-between">
          <Button size="sm" variant="primary" disabled={pending} onClick={() => save(book)}>Save memory</Button>
          <Button size="sm" variant="danger" disabled={pending} onClick={() => confirm
            ? save({ enabled: false, project: "", personal: "", notes: {}, turns: [] }) : setConfirm(true)}>
            {confirm ? "Confirm erase all" : "Erase all"}
          </Button>
        </div>
        <p className="text-muted-foreground">Recent exchanges · {book.turns.length} / 40</p>
        {book.turns.map((t, i) => <div key={i} className="flex items-start gap-2 rounded-2xl bg-white/5 p-3">
          <div className="min-w-0 flex-1 break-words leading-5">
            <button className="text-accent" onClick={() => setBook({ ...book, project: t.project })}>{t.project || "General"}</button>
            <p>{t.request}</p><p className="text-muted-foreground">{t.reply}</p>
          </div>
          <Button size="icon-sm" aria-label="Remove exchange" onClick={() => setBook({ ...book, turns: book.turns.filter((_, n) => n !== i) })}><Trash2 /></Button>
        </div>)}
      </>}
      {page === "tools" && <>
        <div className="grid grid-cols-3 gap-1">
          {shortcuts.map(([id, label]) => <Button key={id} size="sm" variant="glass" className="px-1"
            disabled={pending} onClick={() => run(() => api.shortcut(id, ""), label + " · sent")}>{label}</Button>)}
        </div>
        <Input placeholder="Search in your browser" value={query} onChange={e => setQuery(e.target.value)} />
        <div className="flex gap-1">
          {["Web", "GitHub", "Spotify"].map(label => <Button size="sm" key={label} variant="glass" disabled={!query.trim() || pending}
            onClick={() => run(() => api.shortcut(label.toLowerCase() + "_search", query), "Opened in browser")}><Search size={12}/>{label}</Button>)}
        </div>
        <Button variant="glass" size="sm" onClick={() => open("mcp")}>MCP server · {p.settings.mcp_allowed.length} approved</Button>
      </>}
      {page === "mcp" && <Server {...p} run={run} pending={pending} />}
    </section>
  );
}

function Server({ settings: s, onSave, run, pending }: Props & { run: (fn: () => Promise<void>, text: string) => void; pending: boolean }) {
  const [exe, setExe] = useState(s.mcp_executable);
  const [args, setArgs] = useState(s.mcp_args.join("\n"));
  const [tools, setTools] = useState(s.mcp_allowed);
  const [allowed, setAllowed] = useState(s.mcp_allowed);
  const argv = args.split("\n").filter(Boolean);
  const reset = () => { setTools([]); setAllowed([]); };
  return <>
    <p className="leading-5 text-muted-foreground">Discovery runs the local program. Use a trusted stdio server. Approved tools can run automatically and send results to the model. Arguments are saved in plain text.</p>
    <Input disabled={pending} aria-label="Server path" placeholder="Absolute path to server.exe" value={exe} onChange={e => { setExe(e.target.value); reset(); }} />
    <Textarea disabled={pending} aria-label="Arguments" className="rounded-xl bg-white/5 p-3" placeholder="One argument per line" value={args} onChange={e => { setArgs(e.target.value); reset(); }} />
    <Button size="sm" variant="glass" disabled={pending || !exe.trim()} onClick={() => run(async () => {
      const names = await api.discover(exe, argv);
      setTools(names);
      setAllowed(allowed.filter(t => names.includes(t)));
    }, "Discovery complete")}>Discover tools</Button>
    {tools.map(t => <label key={t} className="flex justify-between gap-2 break-all">{t}
      <Switch checked={allowed.includes(t)} onCheckedChange={v => setAllowed(v ? [...allowed, t] : allowed.filter(x => x !== t))} />
    </label>)}
    <Button size="sm" variant="primary" disabled={pending} onClick={() => run(() => onSave({
      ...s, mcp_executable: exe, mcp_args: argv, mcp_allowed: allowed,
    }), "Tool permissions saved")}>Save permissions</Button>
  </>;
}
