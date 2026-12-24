import { useCallback, useEffect, useState, type FormEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { FilePlus2, FileText, FolderPlus, Folder, RefreshCw, Search, Trash2, TriangleAlert } from 'lucide-react';
import { useWorkspace } from '../app/workspace';
import type { Knowledge, KnowledgeHit, WebProvider } from '../types';
import '../settings/providers.css';
import '../tools/tools.css';
import './knowledge.css';

const KINDS = ['pdf', 'docx', 'txt', 'md', 'markdown', 'csv', 'log', 'html', 'htm'];
const SERVICES: { id: WebProvider; name: string; about: string; key?: string; needsKey?: boolean }[] = [
  { id: 'wikipedia', name: 'Wikipedia', about: 'Free, no key. Good for facts, but it has little recent news.' },
  { id: 'tavily', name: 'Tavily', about: 'Searches the whole web. A free key works best: without one, only a few searches are allowed.', key: 'https://app.tavily.com' },
  { id: 'brave', name: 'Brave Search', about: 'Searches the whole web. Needs a key.', key: 'https://brave.com/search/api', needsKey: true },
];
const day = (ms: number) => new Date(ms).toLocaleDateString('en-CA');
type Row = { id: string; name: string; model: string };

/** Knowledge → the user's files and web search, and which agents may use them. */
export function KnowledgePage() {
  const { connected, snapshot, toast } = useWorkspace();
  const [data, setData] = useState<Knowledge>();
  const [working, setWorking] = useState('');
  const agents = (snapshot?.workspace.agents ?? []).filter(a => !a.external);
  const versions = agents.map(a => `${a.id}:${a.version}`).join();

  const reload = useCallback(async () => {
    if (!connected) return;
    try { setData(await invoke<Knowledge>('knowledge')); } catch (e) { toast(String(e), true); }
  }, [connected, toast]);
  useEffect(() => { void reload(); }, [reload, versions]);
  // Follows the reading of files; slower while nothing is being read.
  const reading = !!data?.progress;
  useEffect(() => {
    if (!connected) return;
    const timer = setInterval(() => void reload(), reading ? 1000 : 5000);
    return () => clearInterval(timer);
  }, [connected, reading, reload]);

  const act = async (what: string, run: () => Promise<unknown>, done?: string) => {
    setWorking(what);
    try { await run(); if (done) toast(done); return true; } catch (e) { toast(String(e), true); return false; } finally { setWorking(''); await reload(); }
  };
  const add = async (directory: boolean) => {
    const picked = await open({ multiple: true, directory, title: directory ? 'Choose folders' : 'Choose files', filters: directory ? undefined : [{ name: 'Documents', extensions: KINDS }] });
    const paths = picked === null ? [] : Array.isArray(picked) ? picked : [picked];
    if (paths.length) await act('add', () => invoke('add_knowledge', { paths }), 'Added. Your files are being read.');
  };
  const give = (id: string, agentId: string, on: boolean) => act('give', () => invoke('give_tool_server', { id, agentId, give: on }));

  return (
    <div className="tl-page">
      <header>
        <h1>Knowledge</h1>
        <p className="pv-hint">Let agents look things up in your own files and on the web, instead of relying only on what their model learned. Answers list the sources they looked at.</p>
      </header>
      {!connected && <p className="pv-hint">Open the desktop app to manage knowledge.</p>}

      <section aria-labelledby="kn-files">
        <div className="kn-head">
          <h2 id="kn-files">Your files</h2>
          {data && data.files > 0 && <span className="pv-kind">{data.files} file{data.files === 1 ? '' : 's'} can be searched</span>}
          <div className="kn-buttons">
            <button type="button" className="pv-btn" disabled={!connected || !!working || !data?.sources.length} onClick={() => void act('check', () => invoke('refresh_knowledge'), 'Checking for changed files.')}><RefreshCw size={15} />Check for changes</button>
            <button type="button" className="pv-btn" disabled={!connected || !!working} onClick={() => void add(false)}><FilePlus2 size={15} />Add files</button>
            <button type="button" className="pv-btn primary" disabled={!connected || !!working} onClick={() => void add(true)}><FolderPlus size={15} />Add a folder</button>
          </div>
        </div>
        <p className="pv-hint">PDF, Word (.docx), text, Markdown and web page files. They are read on this PC and never changed. If an agent uses an online model, the passages it finds are sent to that model.</p>
        {data?.progress && (
          <div className="kn-progress" role="status">
            <progress max={data.progress.total} value={data.progress.done} />
            <span>Reading {data.progress.file} ({data.progress.done + 1} of {data.progress.total})</span>
          </div>
        )}
        {data && !data.sources.length && <p className="pv-hint">Nothing added yet. Add a folder with your notes or documents to begin.</p>}
        <ul className="pv-list">{data?.sources.map(s => (
          <li key={s.id} className="pv-row">
            <div className="pv-row-main">
              <div className="pv-name">{s.folder ? <Folder size={16} strokeWidth={1.5} /> : <FileText size={16} strokeWidth={1.5} />}<strong>{s.path.split(/[\\/]/).filter(Boolean).pop()}</strong>
                <span className="pv-kind">{s.files} file{s.files === 1 ? '' : 's'}</span>{s.missing && <span className="pv-key missing">Not found now</span>}</div>
              <span className="pv-url">{s.path}</span>
              {s.missing && <span className="pv-hint">It may be on a drive that is not connected. What was read before can still be searched.</span>}
              {s.problems.length > 0 && <details className="kn-problems"><summary>{s.problems.length}{s.problems.length === 50 ? '+' : ''} could not be read</summary><ul>{s.problems.map(([name, why]) => <li key={name}><strong>{name}</strong> {why}</li>)}</ul></details>}
            </div>
            <div className="pv-actions"><button type="button" className="pv-btn danger" disabled={!!working} title="Forget it. Your files stay where they are." aria-label={`Forget ${s.path}`} onClick={() => void act('remove', () => invoke('remove_knowledge', { id: s.id }), 'Forgotten. Your own files were not touched.')}><Trash2 size={16} /></button></div>
          </li>
        ))}</ul>
        {!!data?.sources.length && <Who legend="Who may search your files" agents={agents} chosen={data.files_agents} disabled={!!working} onGive={(a, on) => void give('my-files', a, on)} />}
        {!!data?.files && <TryIt />}
      </section>

      <section aria-labelledby="kn-web">
        <h2 id="kn-web">Web search</h2>
        <p className="pv-hint">For recent or changing information. Only the search words are sent to the service you choose; pages are opened directly from this PC.</p>
        {data && <WebService key={`${data.provider}:${data.keys.join()}`} data={data} working={working} act={act} />}
        {data && <Who legend="Who may search the web" agents={agents} chosen={data.web_agents} disabled={!!working} onGive={(a, on) => void give('web-search', a, on)} />}
        <p className="tl-warn"><TriangleAlert size={15} />Search words are written by the agent, so they can include details from your request. Web pages can be wrong: check important answers against their sources.</p>
      </section>
    </div>
  );
}

function Who({ legend, agents, chosen, disabled, onGive }: { legend: string; agents: Row[]; chosen: string[]; disabled: boolean; onGive: (agentId: string, on: boolean) => void }) {
  return (
    <div>
      <fieldset className="tl-agents" disabled={disabled}>
        <legend>{legend}</legend>
        {agents.map(a => <label key={a.id} title={a.model}><input type="checkbox" checked={chosen.includes(a.id)} onChange={e => onGive(a.id, e.target.checked)} />{a.name}<small>{a.model}</small></label>)}
      </fieldset>
      {!chosen.length && <p className="pv-result error">No agent can use this yet. Tick at least one.</p>}
    </div>
  );
}

function WebService({ data, working, act }: { data: Knowledge; working: string; act: (what: string, run: () => Promise<unknown>, done?: string) => Promise<boolean> }) {
  const [chosen, setChosen] = useState<WebProvider>(data.provider);
  const [key, setKey] = useState('');
  const service = SERVICES.find(s => s.id === chosen)!;
  const saved = data.keys.includes(chosen);
  const changed = chosen !== data.provider || !!key.trim();
  const save = (e: FormEvent) => {
    e.preventDefault();
    void act('web', () => invoke('set_web_search', { provider: chosen, key: key.trim() || null }), `${service.name} is used for web search.`);
  };
  return (
    <form className="kn-web" onSubmit={save}>
      <div className="kn-services" role="radiogroup" aria-label="Search service">
        {SERVICES.map(s => (
          <label key={s.id}><input type="radio" name="service" checked={chosen === s.id} onChange={() => { setChosen(s.id); setKey(''); }} />
            <span><strong>{s.name}{s.id === data.provider && <em>In use</em>}</strong><small>{s.about}</small></span></label>
        ))}
      </div>
      {service.key && (
        <label className="tl-name"><span>{service.name} key{service.needsKey ? '' : ' (optional)'}</span>
          <input type="password" autoComplete="off" spellCheck={false} value={key} onChange={e => setKey(e.target.value)} placeholder={saved ? 'Saved. Leave empty to keep it.' : 'Paste your key'} />
          <small className="pv-hint">Get one at {service.key}. It is kept in Windows Credential Manager and tried once before it is saved.</small></label>
      )}
      <div className="tl-foot">
        {saved && <button type="button" className="pv-btn" disabled={!!working} onClick={() => void act('web', () => invoke('set_web_search', { provider: !service.needsKey ? chosen : data.provider === chosen ? 'wikipedia' : data.provider, key: null }).then(() => invoke('set_web_search', { provider: chosen, key: '' })).catch(e => { if (!service.needsKey) throw e; }), 'The key was deleted.')}>Delete the key</button>}
        <button type="submit" className="pv-btn primary" disabled={!!working || !changed || (!!service.needsKey && !saved && !key.trim())}>{working === 'web' ? 'Checking…' : 'Use this service'}</button>
      </div>
    </form>
  );
}

function TryIt() {
  const { toast } = useWorkspace();
  const [query, setQuery] = useState('');
  const [hits, setHits] = useState<KnowledgeHit[]>();
  const [busy, setBusy] = useState(false);
  const search = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    try { setHits(await invoke<KnowledgeHit[]>('search_knowledge', { query })); } catch (err) { toast(String(err), true); } finally { setBusy(false); }
  };
  return (
    <div className="kn-try">
      <form className="tl-search" onSubmit={e => void search(e)}>
        <Search size={18} strokeWidth={1.5} />
        <input type="search" aria-label="Try a search in your files" placeholder="Try it: see what agents would find in your files" value={query} onChange={e => setQuery(e.target.value)} />
        <button type="submit" className="pv-btn" disabled={busy || query.trim().length < 2}>{busy ? 'Searching…' : 'Search'}</button>
      </form>
      {hits && !hits.length && <p className="pv-hint">Nothing fits. The search looks for the words you use, so try words that are in the file.</p>}
      {!!hits?.length && <ul className="kn-hits">{hits.map(h => <li key={`${h.path}:${h.part}`}><strong>{h.file}</strong><small>part {h.part} of {h.parts} · changed {day(h.modified_ms)}</small><p>{h.text}</p></li>)}</ul>}
    </div>
  );
}
