import { useEffect, useRef, useState, type ComponentType } from 'react';
import { Activity, Bell, BookOpen, Bot, Brain, FileText, LayoutDashboard, ListChecks, MessagesSquare, Moon, Search, Settings, ShieldCheck, Sun, Workflow, Wrench } from 'lucide-react';
import { useWorkspace, WorkspaceProvider } from './workspace';
import { WorkflowsPage } from '../workflows/WorkflowsPage';
import { ActivityPage } from '../activity/ActivityPage';
import { ActivityProvider, useActivity } from '../activity/store';
import { ToolsPage } from '../tools/ToolsPage';
import { KnowledgePage } from '../knowledge/KnowledgePage';
import { ProvidersPanel } from '../settings/ProvidersPanel';
import markMint from '../assets/maof-mark-mint.svg';
import './shell.css';

type NavItem = { id: string; label: string; icon: ComponentType<{ size?: number; strokeWidth?: number }> };
// ids are the classic page names: the classic UI listens for the same data-nav clicks.
const NAV: NavItem[] = [
  { id: 'workflows', label: 'Workflows', icon: Workflow },
  { id: 'overview', label: 'Dashboard', icon: LayoutDashboard },
  { id: 'agents', label: 'Agents', icon: Bot },
  { id: 'tools', label: 'Tools', icon: Wrench },
  { id: 'knowledge', label: 'Knowledge', icon: BookOpen },
  { id: 'runs', label: 'Tasks', icon: ListChecks },
  { id: 'research', label: 'Monitoring', icon: Activity },
  { id: 'activity', label: 'Activity', icon: MessagesSquare },
  { id: 'memory', label: 'Memory', icon: Brain },
  { id: 'approvals', label: 'Approvals', icon: ShieldCheck },
  { id: 'documents', label: 'Documents', icon: FileText },
];
const SETTINGS: NavItem = { id: 'settings', label: 'Settings', icon: Settings };
const THEME_KEY = 'maof.theme';

function readTheme(): 'light' | 'dark' {
  try { return localStorage.getItem(THEME_KEY) === 'dark' ? 'dark' : 'light'; } catch { return 'light'; }
}

function Shell() {
  const { connected, snapshot, lastSync } = useWorkspace();
  const [page, setPage] = useState('workflows');
  const [crumb, setCrumb] = useState('New workflow');
  const [query, setQuery] = useState('');
  const [toolQuery, setToolQuery] = useState('');
  const [theme, setTheme] = useState(readTheme);
  const search = useRef<HTMLInputElement>(null);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    try { localStorage.setItem(THEME_KEY, theme); } catch { /* private window */ }
  }, [theme]);

  // The classic pages render into #legacy-root and report their own page changes (e.g. "Open run").
  useEffect(() => {
    const onPage = (e: Event) => setPage((e as CustomEvent<string>).detail);
    window.addEventListener('legacy:page', onPage);
    void import('../legacy-app');
    return () => window.removeEventListener('legacy:page', onPage);
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') { e.preventDefault(); search.current?.focus(); }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const runs = snapshot?.workspace.runs ?? [];
  const activeTasks = runs.filter(r => !['completed', 'failed', 'cancelled'].includes(r.status)).flatMap(r => r.tasks);
  const running = activeTasks.filter(t => t.attempt_id).length;
  const queued = activeTasks.filter(t => ['ready', 'waiting'].includes(t.status)).length;
  const approvals = runs.flatMap(r => r.tasks).filter(t => t.status === 'approval').length;
  // Problems logged since the Activity page was last open.
  const { entries } = useActivity();
  const [seen, setSeen] = useState(0);
  const newest = entries[entries.length - 1]?.id ?? 0;
  useEffect(() => { if (page === 'activity') setSeen(newest); }, [page, newest]);
  const problems = entries.filter(e => e.id > seen && e.level === 'error').length;
  const badges: Record<string, number> = { activity: problems, runs: activeTasks.filter(t => !['completed', 'failed', 'cancelled'].includes(t.status)).length, approvals };
  // Pages reached from inside other pages (no sidebar item), e.g. Agents → Add agent → Local models.
  const current = [...NAV, SETTINGS, { id: 'models', label: 'Agents', icon: Bot }].find(n => n.id === page) ?? NAV[0]!;

  const navButton = (item: NavItem) => {
    const Icon = item.icon;
    const selected = item.id === page;
    return (
      <button key={item.id} type="button" className="mx-nav-item" data-nav={item.id} aria-current={selected ? 'page' : undefined} onClick={() => { setToolQuery(''); setPage(item.id); }}>
        <Icon size={20} strokeWidth={1.5} />
        <span>{item.label}</span>
        {item.id === 'workflows' && <span className="mx-nav-home">Home</span>}
        {!!badges[item.id] && <span className="mx-nav-badge">{badges[item.id]}</span>}
      </button>
    );
  };

  return (
    <div className="mx-shell">
      <aside className="mx-sidebar">
        <div className="mx-logo"><img src={markMint} width={28} height={28} alt="" /><span>MAOF</span></div>
        <nav className="mx-nav" aria-label="Main">{NAV.map(navButton)}</nav>
        <div className="mx-sidebar-bottom">
          <nav className="mx-nav" aria-label="Workspace">{navButton(SETTINGS)}</nav>
          <div className="mx-version">v0.1.0</div>
        </div>
      </aside>
      <div className="mx-main">
        <header className="mx-topbar">
          <span className="mx-crumb-root">{current.label}</span>
          <span className="mx-crumb-sep" aria-hidden="true">›</span>
          <span className="mx-crumb">{page === 'workflows' ? crumb : page === 'models' ? 'Local models' : page === 'activity' ? 'Live' : page === 'tools' ? 'Add and share' : page === 'knowledge' ? 'Files and web' : 'Workspace'}</span>
          <div className="mx-search">
            <Search size={20} strokeWidth={1.5} />
            <input ref={search} type="search" placeholder="Search agents, tasks, workflows" aria-label="Search workflows" value={query} onChange={e => setQuery(e.target.value)} />
            <kbd>Ctrl K</kbd>
          </div>
          <button type="button" className="mx-icon-btn" title="Notifications are not available yet" aria-label="Notifications"><Bell size={20} strokeWidth={1.5} /></button>
          <button type="button" className="mx-icon-btn" title={theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'} aria-label="Toggle theme" onClick={() => setTheme(t => (t === 'dark' ? 'light' : 'dark'))}>
            {theme === 'dark' ? <Sun size={20} strokeWidth={1.5} /> : <Moon size={20} strokeWidth={1.5} />}
          </button>
          <div className="mx-avatar" title="Local workspace (offline)">ME</div>
        </header>
        <main className="mx-content">
          {/* Kept mounted so an open plan or run is still there when you come back. */}
          <div className="mx-keep" hidden={page !== 'workflows'}><WorkflowsPage query={query} onCrumb={setCrumb} onFindTool={q => { setToolQuery(q); setPage('tools'); }} /></div>
          {page === 'activity' && <ActivityPage />}
          {page === 'tools' && <ToolsPage key={toolQuery} initialQuery={toolQuery} />}
          {page === 'knowledge' && <KnowledgePage />}
          {page === 'settings' && <ProvidersPanel />}
          <div id="legacy-root" className="legacy-host" data-hidden={['workflows', 'activity', 'tools', 'knowledge'].includes(page)} />
        </main>
        <footer className="mx-status">
          <span className={`mx-status-dot${connected && snapshot?.runtime.driver_running ? '' : ' off'}`} />
          <span>{!connected ? 'Browser preview · engine not connected' : snapshot?.runtime.driver_running ? 'Engine running' : 'Engine stopped'}</span>
          {connected && <span>{running} agent{running === 1 ? '' : 's'} running · {queued} task{queued === 1 ? '' : 's'} queued</span>}
          <span className="mx-status-sync">{lastSync ? `Last sync ${lastSync.toLocaleTimeString('en-GB')}` : ''}</span>
        </footer>
      </div>
    </div>
  );
}

export function App() {
  return <WorkspaceProvider><ActivityProvider><Shell /></ActivityProvider></WorkspaceProvider>;
}
