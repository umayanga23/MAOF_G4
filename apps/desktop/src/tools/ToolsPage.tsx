import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Download, ExternalLink, Plus, RefreshCw, Search, ShieldCheck, Trash2, TriangleAlert } from 'lucide-react';
import { useWorkspace } from '../app/workspace';
import type { FoundTool, ToolField, ToolServer } from '../types';
import '../settings/providers.css';
import './tools.css';

const SUGGESTIONS = ['gmail', 'whatsapp', 'playwright', 'calendar', 'notion', 'files'];
type Draft = { found?: FoundTool; name: string; description: string; command: string; args: string[]; fields: ToolField[] };

const compact = (n: number) => new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 }).format(n);
/** Tool pages elsewhere read this list too: the plan page and the agent editor. */
export const loadToolServers = () => invoke<ToolServer[]>('tool_servers');

/** Splits a command line; quotes keep spaces together. */
function splitCommand(line: string) {
  return [...line.matchAll(/"([^"]*)"|(\S+)/g)].map(m => m[1] ?? m[2] ?? '');
}

/** Tools → search the public registry, add servers, choose who may use them. */
export function ToolsPage({ initialQuery }: { initialQuery: string }) {
  const { connected, snapshot, toast } = useWorkspace();
  const [servers, setServers] = useState<ToolServer[]>();
  const [query, setQuery] = useState(initialQuery);
  const [results, setResults] = useState<FoundTool[]>();
  const [searching, setSearching] = useState(false);
  const [error, setError] = useState('');
  const [draft, setDraft] = useState<Draft>();
  const searchId = useRef(0);
  const agents = (snapshot?.workspace.agents ?? []).filter(a => !a.external);
  const versions = agents.map(a => `${a.id}:${a.version}`).join();

  const reload = useCallback(async () => {
    if (!connected) return;
    try { setServers((await loadToolServers()).filter(s => !s.built_in)); } catch (e) { toast(String(e), true); }
  }, [connected, toast]);
  useEffect(() => { void reload(); }, [reload, versions]);

  const search = useCallback(async (text: string) => {
    if (text.trim().length < 2) return;
    const id = ++searchId.current;
    setSearching(true); setError('');
    try {
      const found = await invoke<FoundTool[]>('search_tools', { query: text });
      if (id === searchId.current) setResults(found);
    } catch (e) {
      if (id === searchId.current) { setResults(undefined); setError(String(e)); }
    } finally { if (id === searchId.current) setSearching(false); }
  }, []);
  // Arriving from a plan's "Find a tool" button searches at once.
  useEffect(() => { if (connected && initialQuery) { setQuery(initialQuery); void search(initialQuery); } }, [connected, initialQuery, search]);

  const choose = (f: FoundTool) => setDraft({ found: f, name: f.title, description: f.description, command: f.command, args: f.args, fields: f.fields });
  const added = (names: string[]) => new Set(names);
  const have = added((servers ?? []).map(s => s.registry_name).filter(Boolean));

  return (
    <div className="tl-page">
      <header>
        <h1>Tools</h1>
        <p className="pv-hint">Add outside tools, such as mail, chat or a web browser, and choose which agents may use each one. Tools run on this PC. Sending, deleting and paying always ask you first. Searching your files and the web is built in: see Knowledge.</p>
      </header>
      {!connected && <p className="pv-hint">Open the desktop app to manage tools.</p>}

      <section aria-labelledby="tl-yours">
        <h2 id="tl-yours">Your tools</h2>
        {servers?.length === 0 && <p className="pv-hint">None yet. Search below to add your first one.</p>}
        <ul className="pv-list">{servers?.map(s => <ServerCard key={s.id} server={s} agents={agents} onChange={reload} />)}</ul>
      </section>

      <section aria-labelledby="tl-find">
        <h2 id="tl-find">Find a tool</h2>
        <form className="tl-search" onSubmit={e => { e.preventDefault(); void search(query); }}>
          <Search size={18} strokeWidth={1.5} />
          <input type="search" aria-label="Search tools" placeholder="Search, for example gmail" value={query} onChange={e => setQuery(e.target.value)} disabled={!connected} />
          <button type="submit" className="pv-btn primary" disabled={!connected || searching || query.trim().length < 2}>{searching ? 'Searching…' : 'Search'}</button>
        </form>
        <div className="tl-chips">
          {SUGGESTIONS.map(s => <button key={s} type="button" className="tl-chip" disabled={!connected} onClick={() => { setQuery(s); void search(s); }}>{s}</button>)}
          <button type="button" className="tl-chip" disabled={!connected} onClick={() => setDraft({ name: '', description: '', command: '', args: [], fields: [] })}><Plus size={13} />Add by hand</button>
        </div>
        <p className="tl-warn"><TriangleAlert size={15} />Results come from the public MCP registry. Anyone can publish there and nobody checks that a tool is safe, so prefer publishers you know and tools many people use.</p>
        {error && <p className="pv-result error" role="alert">{error}</p>}
        {results && !results.length && <p className="pv-hint">Nothing found. Try one simple word, such as the service’s name.</p>}
        <ul className="pv-list">
          {results?.map(f => (
            <li key={f.name} className={`pv-row${f.blocked ? ' tl-blocked' : ''}`}>
              <div className="pv-row-main">
                <div className="pv-name"><strong>{f.title}</strong><span className="pv-kind">by {f.publisher}</span>
                  {f.weekly_downloads != null && <span className="pv-kind"><Download size={12} /> {compact(f.weekly_downloads)} a week</span>}
                  {f.online && <span className="pv-key missing">Online</span>}</div>
                <span className="tl-about">{f.description}</span>
                {f.blocked && <span className="pv-url">{f.blocked}</span>}
              </div>
              <div className="pv-actions">
                {!f.blocked && <button type="button" className="pv-btn primary" disabled={have.has(f.name)} onClick={() => choose(f)}>{have.has(f.name) ? 'Added' : 'Review and add'}</button>}
              </div>
            </li>
          ))}
        </ul>
      </section>

      {draft && <AddDialog draft={draft} onClose={() => setDraft(undefined)} onAdded={async () => { setDraft(undefined); await reload(); }} />}
    </div>
  );
}

function FieldInputs({ fields, values, saved, onChange }: { fields: ToolField[]; values: Record<string, string>; saved?: string[]; onChange: (name: string, value: string) => void }) {
  const optional = fields.filter(f => !f.required);
  return (
    <div className="tl-fields">
      {inputs(fields.filter(f => f.required))}
      {optional.length > 0 && <details><summary>Optional settings ({optional.length})</summary><div className="tl-fields">{inputs(optional)}</div></details>}
    </div>
  );
  function inputs(list: ToolField[]) {
    return list.map(f => (
        <label key={f.name}>
          <span>{f.argument ? f.name.replace(/^ARG_\d+_/, '').replace(/_/g, ' ').toLowerCase() : f.name}{f.required ? ' *' : ''}</span>
          <input type={f.secret ? 'password' : 'text'} autoComplete="off" spellCheck={false} value={values[f.name] ?? ''}
            placeholder={saved?.includes(f.name) ? 'Saved. Leave empty to keep it.' : f.required ? 'Required' : 'Optional'} onChange={e => onChange(f.name, e.target.value)} />
          {f.description && <small>{f.description}</small>}
        </label>
      ));
  }
}

function AddDialog({ draft, onClose, onAdded }: { draft: Draft; onClose: () => void; onAdded: () => Promise<void> }) {
  const { toast } = useWorkspace();
  const manual = !draft.found;
  const dialog = useRef<HTMLDialogElement>(null);
  const [name, setName] = useState(draft.name);
  const [line, setLine] = useState('');
  const [settings, setSettings] = useState('');
  const [values, setValues] = useState<Record<string, string>>(Object.fromEntries(draft.fields.map(f => [f.name, f.value])));
  const [working, setWorking] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => { dialog.current?.showModal(); }, []);

  const add = async (e: FormEvent) => {
    e.preventDefault();
    const [command = '', ...args] = manual ? splitCommand(line) : [draft.command, ...draft.args];
    // By hand: NAME=value lines. They are treated as secret because we cannot tell.
    const fields: ToolField[] = manual
      ? settings.split('\n').map(l => l.trim()).filter(Boolean).map(l => {
          const at = l.indexOf('=');
          return { name: at < 0 ? l : l.slice(0, at).trim(), value: at < 0 ? '' : l.slice(at + 1).trim(), description: '', required: true, secret: true, argument: false };
        })
      : draft.fields.map(f => ({ ...f, value: (values[f.name] ?? '').trim() }));
    setWorking(true); setError('');
    try {
      await invoke('add_tool_server', { server: { name, description: draft.description, registry_name: draft.found?.name ?? '', link: draft.found?.link ?? '', command, args, fields } });
      toast(`${name} is ready. Choose which agents may use it.`);
      await onAdded();
    } catch (err) { setError(String(err)); setWorking(false); }
  };

  return (
    <dialog ref={dialog} className="tl-dialog" aria-labelledby="tl-add" onCancel={e => { e.preventDefault(); if (!working) onClose(); }}>
      <form onSubmit={e => void add(e)}>
        <h2 id="tl-add">{manual ? 'Add a tool by hand' : `Add ${draft.name}?`}</h2>
        {draft.found && (
          <dl className="tl-facts">
            <dt>Published by</dt><dd>{draft.found.publisher}{draft.found.weekly_downloads != null && ` · downloaded ${compact(draft.found.weekly_downloads)} times last week`}</dd>
            <dt>What it does</dt><dd>{draft.found.description || 'No description'}</dd>
            {draft.found.link && <><dt>Source</dt><dd className="tl-link"><ExternalLink size={13} />{draft.found.link}</dd></>}
            <dt>This will run</dt><dd><code>{[draft.command, ...draft.args].join(' ')}</code></dd>
          </dl>
        )}
        <label className="tl-name"><span>Name</span><input required maxLength={80} value={name} onChange={e => setName(e.target.value)} /></label>
        {manual && <>
          <label className="tl-name"><span>Command that starts it</span><input required spellCheck={false} placeholder="npx -y some-mcp-server" value={line} onChange={e => setLine(e.target.value)} /></label>
          <label className="tl-name"><span>Settings or keys it needs, one per line (optional)</span><textarea rows={3} spellCheck={false} placeholder="API_KEY=…" value={settings} onChange={e => setSettings(e.target.value)} /></label>
        </>}
        {draft.fields.length > 0 && <FieldInputs fields={draft.fields} values={values} onChange={(n, v) => setValues(old => ({ ...old, [n]: v }))} />}
        <p className="tl-warn"><TriangleAlert size={15} />This downloads and runs the publisher’s program on your PC with your Windows account’s access, so it could read your files. Add it only if you trust the publisher.</p>
        <p className="pv-hint">Keys are kept in Windows Credential Manager, not in the workspace or logs.</p>
        {error && <p className="pv-result error" role="alert">{error}</p>}
        {working && <p className="pv-hint" role="status">Downloading and starting it. The first time can take a few minutes…</p>}
        <div className="tl-foot">
          <button type="button" className="pv-btn" onClick={onClose} disabled={working}>Cancel</button>
          <button type="submit" className="pv-btn primary" disabled={working}>{working ? 'Adding…' : 'I trust it, add it'}</button>
        </div>
      </form>
    </dialog>
  );
}

function ServerCard({ server: s, agents, onChange }: { server: ToolServer; agents: { id: string; name: string; model: string }[]; onChange: () => Promise<void> }) {
  const { toast } = useWorkspace();
  const [working, setWorking] = useState('');
  const [editing, setEditing] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [values, setValues] = useState<Record<string, string>>(Object.fromEntries(s.fields.filter(f => !f.secret).map(f => [f.name, f.value])));

  const act = async (what: string, run: () => Promise<unknown>, done?: string) => {
    setWorking(what);
    try { await run(); if (done) toast(done); await onChange(); return true; } catch (e) { toast(String(e), true); await onChange(); return false; } finally { setWorking(''); }
  };
  const asks = s.tools.filter(t => t.risk === 'destructive').length;

  return (
    <li className="pv-row tl-card" data-server={s.id}>
      <div className="pv-row-main">
        <div className="pv-name"><strong>{s.name}</strong>
          <span className={`pv-key ${s.enabled ? 'ok' : 'missing'}`}>{s.enabled ? 'On' : 'Off'}</span>
          <span className="pv-kind">{s.tools.length} action{s.tools.length === 1 ? '' : 's'} · {asks} ask you first</span></div>
        {s.description && <span className="tl-about">{s.description}</span>}
        <fieldset className="tl-agents" disabled={!!working}>
          <legend>Who may use it</legend>
          {agents.map(a => (
            <label key={a.id} title={a.model}><input type="checkbox" checked={s.agents.includes(a.id)}
              onChange={e => void act('give', () => invoke('give_tool_server', { id: s.id, agentId: a.id, give: e.target.checked }))} />{a.name}<small>{a.model}</small></label>
          ))}
        </fieldset>
        {!s.agents.length && s.enabled && <span className="pv-result error">No agent can use it yet. Tick at least one.</span>}
        <details className="tl-actions">
          <summary>Actions and when to ask you</summary>
          <p className="pv-hint">When asking is off, the agent acts on its own. In a web browser that includes clicking buttons such as Send or Buy.</p>
          <ul>{s.tools.map(t => (
            <li key={t.name}>
              <label title={t.always_ask ? 'This sends, deletes or pays, so you are always asked.' : undefined}>
                <input type="checkbox" checked={t.risk === 'destructive'} disabled={t.always_ask || !!working} aria-label={`Ask me before ${t.name}`}
                  onChange={e => void act('ask', () => invoke('set_tool_ask', { id: s.id, tool: t.name, ask: e.target.checked }))} />
                {t.always_ask ? <ShieldCheck size={13} /> : null}Ask me</label>
              <div><strong>{t.name.replace(/[_-]/g, ' ')}</strong><span>{t.description}</span></div>
            </li>
          ))}</ul>
        </details>
        {editing && (
          <form className="tl-edit" onSubmit={async e => { e.preventDefault(); if (await act('save', () => invoke('refresh_tool_server', { id: s.id, values }), 'Saved, and it still works.')) setEditing(false); }}>
            <FieldInputs fields={s.fields} values={values} saved={s.saved} onChange={(n, v) => setValues(old => ({ ...old, [n]: v }))} />
            <div className="tl-foot"><button type="button" className="pv-btn" onClick={() => setEditing(false)}>Cancel</button><button type="submit" className="pv-btn primary" disabled={!!working}>{working === 'save' ? 'Checking…' : 'Save'}</button></div>
          </form>
        )}
        {removing && (
          <div className="tl-confirm" role="alert">Remove {s.name}? Its saved keys are deleted and agents lose it.
            <button type="button" className="pv-btn" onClick={() => setRemoving(false)}>Keep it</button>
            <button type="button" className="pv-btn danger" disabled={!!working} onClick={() => void act('remove', () => invoke('remove_tool_server', { id: s.id }), `${s.name} was removed.`)}>Remove</button>
          </div>
        )}
      </div>
      <div className="pv-actions">
        <button type="button" className="pv-btn" disabled={!!working} onClick={() => void act('test', () => invoke('refresh_tool_server', { id: s.id, values: {} }), `${s.name} works.`)}><RefreshCw size={15} />{working === 'test' ? 'Testing…' : 'Test'}</button>
        {s.fields.length > 0 && <button type="button" className="pv-btn" disabled={!!working} onClick={() => setEditing(v => !v)}>Settings</button>}
        <button type="button" className="pv-btn" disabled={!!working} onClick={() => void act('switch', () => invoke('set_tool_server_enabled', { id: s.id, on: !s.enabled }))}>{s.enabled ? 'Turn off' : 'Turn on'}</button>
        <button type="button" className="pv-btn danger" disabled={!!working} onClick={() => setRemoving(true)} aria-label={`Remove ${s.name}`}><Trash2 size={16} /></button>
      </div>
    </li>
  );
}
