import { useMemo, useState } from 'react';
import { Copy, FolderOpen, Pause, Play, Search, Trash2, X } from 'lucide-react';
import { useWorkspace } from '../app/workspace';
import { ActivityFeed, Avatar, DETAIL_LEVELS } from './ActivityFeed';
import { useActivity, type ActivityEntry } from './store';

type Show = keyof typeof DETAIL_LEVELS;
const SHOW: { id: Show; label: string; hint: string }[] = [
  { id: 'important', label: 'Main events', hint: 'Messages, decisions, tool actions and problems' },
  { id: 'problems', label: 'Problems only', hint: 'Warnings and errors' },
  { id: 'everything', label: 'Everything', hint: 'Also technical details: prompts, timings, internal steps' },
];

/** Agents (and supervisors) busy right now, from the engine state. */
export function useWorkingNow() {
  const { snapshot } = useWorkspace();
  return useMemo(() => {
    const out: { key: string; agent: string; doing: string; run: string }[] = [];
    for (const r of snapshot?.workspace.runs ?? []) {
      if (['completed', 'failed', 'cancelled'].includes(r.status)) continue;
      for (const t of r.tasks) {
        if (t.attempt_id) out.push({ key: `${r.id}/${t.definition.id}`, agent: t.agent.name, doing: t.tool_loop?.pending?.status === 'approved' ? `using “${t.tool_loop.pending.tool.replace(/_/g, ' ')}”` : `working on “${t.definition.name}”`, run: r.name });
      }
      if (r.supervision?.attempt_id) out.push({ key: `${r.id}/sv`, agent: r.supervision.supervisor.name, doing: 'reviewing the progress', run: r.name });
    }
    return out;
  }, [snapshot]);
}

export function WorkingNow({ runId }: { runId?: string }) {
  const { snapshot } = useWorkspace();
  const all = useWorkingNow();
  const busy = runId ? all.filter(w => w.key.startsWith(`${runId}/`)) : all;
  const running = snapshot?.workspace.runs.some(r => r.status === 'running' && (!runId || r.id === runId));
  if (!busy.length) return running ? <p className="ac-now idle">Nobody is working this moment — waiting for the next step.</p> : null;
  return (
    <div className="ac-now">
      {busy.map(w => (
        <span key={w.key} className="ac-now-chip">
          <span className="ac-pulse" aria-hidden="true" />
          <Avatar name={w.agent} size={20} />
          <strong>{w.agent}</strong> is {w.doing}<span className="ac-typing" aria-hidden="true"><i /><i /><i /></span>
        </span>
      ))}
    </div>
  );
}

function asText(entries: ActivityEntry[]) {
  return entries.map(e => {
    const who = e.to ? `${e.from ?? 'MAOF'} → ${e.to}` : e.from ?? 'MAOF';
    const where = [e.run_name, e.task].filter(Boolean).join(' / ');
    return `${new Date(e.at_ms).toLocaleString()}  [${e.level.toUpperCase()}] ${who}: ${e.title}${where ? `  (${where})` : ''}${e.body ? `\n    ${e.body.replace(/\n/g, '\n    ')}` : ''}`;
  }).join('\n');
}

export function ActivityPage() {
  const { entries, folder, clear } = useActivity();
  const { toast, connected } = useWorkspace();
  const [show, setShow] = useState<Show>('important');
  const [agent, setAgent] = useState('');
  const [run, setRun] = useState('');
  const [query, setQuery] = useState('');
  const [follow, setFollow] = useState(true);
  const [frozen, setFrozen] = useState<ActivityEntry[] | null>(null);

  const source = frozen ?? entries;
  const agents = useMemo(() => {
    const counts = new Map<string, { n: number; problems: number }>();
    for (const e of source) {
      for (const who of [e.from, e.to]) {
        if (!who || who === 'MAOF' || who === 'Team' || who.startsWith('MAOF')) continue;
        const c = counts.get(who) ?? { n: 0, problems: 0 };
        c.n += 1;
        if (who === e.from && (e.level === 'error' || e.level === 'warning')) c.problems += 1;
        counts.set(who, c);
      }
    }
    return [...counts.entries()].sort((a, b) => (a[0] === 'You' ? -1 : b[0] === 'You' ? 1 : b[1].n - a[1].n));
  }, [source]);
  const runs = useMemo(() => {
    const seen = new Map<string, string>();
    for (const e of source) if (e.run_id && !seen.has(e.run_id)) seen.set(e.run_id, e.run_name ?? e.run_id.slice(0, 8));
    return [...seen.entries()].reverse();
  }, [source]);

  const shown = useMemo(() => {
    const levels = DETAIL_LEVELS[show]!;
    const q = query.trim().toLowerCase();
    return source.filter(e => levels.includes(e.level)
      && (!agent || e.from === agent || e.to === agent)
      && (!run || e.run_id === run)
      && (!q || [e.title, e.body, e.from, e.to, e.task, e.run_name].some(v => v?.toLowerCase().includes(q))));
  }, [source, show, agent, run, query]);

  const togglePause = () => {
    if (frozen) { setFrozen(null); setFollow(true); } else { setFrozen(entries); setFollow(false); }
  };
  const copy = async () => {
    try { await navigator.clipboard.writeText(asText(shown)); toast(`Copied ${shown.length} entr${shown.length === 1 ? 'y' : 'ies'}.`); }
    catch { toast('Could not copy to the clipboard.', true); }
  };

  return (
    <div className="ac-page">
      <header className="ac-header">
        <div>
          <h1 className="wf-h1">Activity</h1>
          <p className="wf-small">What your agents say to each other, what each one is doing, and why — live.</p>
        </div>
        <div className="ac-actions">
          <button type="button" className="wf-btn wf-btn-outline" onClick={togglePause} title={frozen ? 'Show new activity again' : 'Stop the list from changing while you read'}>
            {frozen ? <><Play size={16} strokeWidth={1.75} />Resume live</> : <><Pause size={16} strokeWidth={1.75} />Pause</>}
          </button>
          <button type="button" className="wf-btn wf-btn-outline" onClick={() => void copy()} disabled={!shown.length} title="Copy the entries shown as text"><Copy size={16} strokeWidth={1.75} />Copy</button>
          <button type="button" className="wf-btn wf-btn-ghost" onClick={() => { setFrozen(null); clear(); }} title="Empty this view. The saved log files are kept."><Trash2 size={16} strokeWidth={1.75} />Clear view</button>
        </div>
      </header>

      <WorkingNow />

      <div className="ac-toolbar">
        <div className="ac-search">
          <Search size={16} strokeWidth={1.75} />
          <input type="search" placeholder="Search messages, agents, steps…" value={query} onChange={e => setQuery(e.target.value)} aria-label="Search activity" />
        </div>
        <div className="wf-segmented" role="tablist" aria-label="How much to show">
          {SHOW.map(s => <button key={s.id} type="button" role="tab" aria-selected={show === s.id} title={s.hint} onClick={() => setShow(s.id)}>{s.label}</button>)}
        </div>
        <select className="ac-select" value={run} onChange={e => setRun(e.target.value)} aria-label="Run">
          <option value="">All runs</option>
          {runs.map(([id, name]) => <option key={id} value={id}>{name} · {id.slice(0, 6)}</option>)}
        </select>
      </div>

      {agents.length > 0 && (
        <div className="ac-agents" role="toolbar" aria-label="Show one agent">
          <button type="button" className={`ac-agent${agent ? '' : ' on'}`} onClick={() => setAgent('')}>Everyone</button>
          {agents.map(([name, c]) => (
            <button key={name} type="button" className={`ac-agent${agent === name ? ' on' : ''}`} onClick={() => setAgent(agent === name ? '' : name)} title={`Only what ${name} said, did or received`}>
              <Avatar name={name} size={20} />{name}<span className="ac-count">{c.n}</span>{c.problems > 0 && <span className="ac-count bad" title="Warnings and errors">{c.problems}</span>}
            </button>
          ))}
          {agent && <button type="button" className="ac-agent clear" onClick={() => setAgent('')} aria-label="Show everyone"><X size={14} strokeWidth={2} /></button>}
        </div>
      )}

      {frozen && <p className="ac-paused">Paused — {entries.length - frozen.length} new entr{entries.length - frozen.length === 1 ? 'y' : 'ies'} waiting. Press Resume live to see them.</p>}
      <ActivityFeed className="ac-page-feed" entries={shown} follow={follow} onAgent={name => setAgent(name)}
        empty={!connected ? 'Open the desktop app to see live activity.' : entries.length ? 'Nothing matches these filters.' : 'Nothing has happened yet. Start a workflow and its conversation appears here.'} />
      {folder && <p className="ac-folder"><FolderOpen size={14} strokeWidth={1.75} />Saved daily (kept 14 days) in <code>{folder}</code></p>}
    </div>
  );
}
