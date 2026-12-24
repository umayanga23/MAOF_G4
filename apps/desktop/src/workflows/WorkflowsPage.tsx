import { useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useWorkspace } from '../app/workspace';
import type { Plan as SupervisorPlan, Run, Workflow } from '../types';
import { DEMO_PLAN } from './demo';
import { levels } from './model';
import { Badge, PlanView, type Supervised } from './PlanView';
import './workflows.css';

const EXAMPLES = ['Weekly market report', 'Triage support tickets', 'Review a pull request'];
const DEMO_PROMPT = 'Every Monday, research market news, write a short report, have it reviewed, then email it to the team.';
// Template cards from the design, shown when no engine is connected. Each opens the sample plan.
const DEMO_TEMPLATES = [
  { name: 'Research → Write → Review', detail: '3 agents · sequential' },
  { name: 'Triage and route', detail: '4 agents · with decision' },
  { name: 'Data clean-up', detail: '2 agents · parallel' },
  { name: 'Code review loop', detail: '3 agents · repeats up to 3×' },
];

type Open = { kind: 'demo' } | { kind: 'workflow'; id: string } | { kind: 'planned'; supervised: Supervised } | { kind: 'run'; id: string } | null;

const FINISHED = ['completed', 'failed', 'cancelled'];
const RUN_BADGE: Record<string, [string, string]> = {
  running: ['running', 'Running'], paused: ['paused', 'Paused'], stopping: ['paused', 'Stopping'], interrupted: ['failed', 'Interrupted'],
  completed: ['completed', 'Completed'], failed: ['failed', 'Failed'], cancelled: ['idle', 'Cancelled'],
};

/** A planned run, as the plan it was started from (for reopening it). */
function supervisedFromRun(run: Run): Supervised {
  const s = run.supervision!;
  return {
    supervisor: s.supervisor.name,
    plan: {
      supervisor_id: s.supervisor.id,
      summary: s.summary,
      rule_based: false,
      tasks: run.tasks.map(t => ({ id: t.definition.id, name: t.definition.name, agent_id: t.agent.id, instructions: t.definition.instructions ?? '', dependencies: t.definition.dependencies, retry_limit: t.definition.retry_limit ?? null,
        // Without these, running it again would only produce text.
        uses_pc: !t.definition.text_only, tool: t.definition.tool_group?.startsWith('mcp:') ? t.definition.tool_group : null })),
    },
  };
}

function ago(ms: number) {
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86400) return `${Math.round(s / 3600)} h ago`;
  return new Date(ms).toLocaleDateString();
}

function describe(workflow: Workflow) {
  const agents = new Set(workflow.tasks.map(t => t.agent_id)).size;
  const depth = levels(workflow.tasks);
  const parallel = depth && new Set(depth.values()).size < workflow.tasks.length;
  return `${agents} agent${agents === 1 ? '' : 's'} · ${parallel ? 'parallel' : 'sequential'}`;
}

export function WorkflowsPage({ query, onCrumb, onFindTool }: { query: string; onCrumb: (label: string) => void; onFindTool: (query: string) => void }) {
  const { connected, snapshot, toast, send, busy } = useWorkspace();
  const [open, setOpen] = useState<Open>(null);
  const [prompt, setPrompt] = useState('');
  const [plannerId, setPlannerId] = useState('');
  const [planning, setPlanning] = useState(false);
  const workflows = snapshot?.workspace.workflows ?? [];
  const agents = snapshot?.workspace.agents ?? [];
  const planners = agents.filter(a => a.supervisor && !a.external);
  const planner = planners.find(a => a.id === plannerId) ?? planners[0];
  const live = snapshot?.workspace.settings.mode !== 'demo';

  const generate = async () => {
    if (!connected) { setOpen({ kind: 'demo' }); return; }
    if (!prompt.trim()) { toast('Describe the work first.', true); return; }
    if (!planner) { toast('No planner agent yet. In Agents, edit an agent that uses a local or cloud model and tick “Planner (supervisor) agent”.', true); return; }
    setPlanning(true);
    try {
      const plan = await invoke<SupervisorPlan>('suggest_plan', { supervisorId: planner.id, prompt: prompt.trim() });
      setOpen({ kind: 'planned', supervised: { plan, supervisor: planner.name } });
    } catch (e) {
      toast(String(e), true);
    } finally {
      setPlanning(false);
    }
  };
  const workflow = open?.kind === 'workflow' ? workflows.find(w => w.id === open.id) : undefined;
  const runs = snapshot?.workspace.runs ?? [];
  const openRun = open?.kind === 'run' ? runs.find(r => r.id === open.id) : undefined;
  const activeRuns = runs.filter(r => !FINISHED.includes(r.status));
  const recentRuns = runs.filter(r => FINISHED.includes(r.status)).sort((a, b) => b.started_at - a.started_at).slice(0, 4);

  useEffect(() => {
    onCrumb(open?.kind === 'planned' ? 'Suggested plan' : open?.kind === 'demo' ? DEMO_PLAN.name : open?.kind === 'run' ? openRun?.name ?? 'Run' : workflow?.name ?? 'New workflow');
  }, [open, workflow, openRun?.name, onCrumb]);

  const q = query.trim().toLowerCase();
  const cards = useMemo(() => (connected
    ? workflows.map(w => ({ key: w.id, name: w.name, detail: describe(w), open: () => setOpen({ kind: 'workflow', id: w.id }) }))
    : DEMO_TEMPLATES.map(t => ({ key: t.name, name: t.name, detail: `${t.detail} · demo`, open: () => setOpen({ kind: 'demo' }) }))
  ).filter(c => !q || c.name.toLowerCase().includes(q)), [connected, workflows, q]);

  if (open?.kind === 'planned') return <PlanView key={JSON.stringify(open.supervised.plan)} supervised={open.supervised} prompt={prompt.trim()} onBack={() => setOpen(null)} onFindTool={onFindTool} onReplan={() => void generate()} planning={planning} />;
  if (open?.kind === 'demo') return <PlanView key="demo" demo onBack={() => setOpen(null)} prompt={prompt} />;
  if (workflow) return <PlanView key={workflow.id} workflow={workflow} onBack={() => setOpen(null)} prompt={prompt} />;
  if (openRun) {
    if (openRun.supervision) return <PlanView key={openRun.id} supervised={supervisedFromRun(openRun)} prompt={openRun.prompt} initialRunId={openRun.id} onBack={() => setOpen(null)} />;
    const saved = workflows.find(w => w.name === openRun.name);
    const asWorkflow: Workflow = saved ?? { id: `run-${openRun.id}`, name: openRun.name, tasks: openRun.tasks.map(t => ({ ...t.definition, agent_id: t.agent.id })) };
    return <PlanView key={openRun.id} workflow={asWorkflow} prompt={openRun.prompt} initialRunId={openRun.id} onBack={() => setOpen(null)} />;
  }

  const runRow = (r: Run) => {
    const done = r.tasks.filter(t => t.status === 'completed').length;
    const [tone, label] = RUN_BADGE[r.status] ?? ['idle', r.status];
    const control = (action: 'stop' | 'recover' | 'resume') => void send({ type: 'control', run_id: r.id, action });
    return (
      <div key={r.id} className="wf-run-row">
        <Badge tone={tone}>{label}</Badge>
        <button type="button" className="wf-run-open" onClick={() => setOpen({ kind: 'run', id: r.id })} title="Open this run and its conversation">
          <strong>{r.name}</strong>
          <span className="wf-small">{r.prompt ? `“${r.prompt.length > 90 ? `${r.prompt.slice(0, 90)}…` : r.prompt}” · ` : ''}{done} of {r.tasks.length} steps · started {ago(r.started_at)}</span>
        </button>
        <span className="wf-row-tight wf-push">
          {r.status === 'interrupted' && <>
            <button type="button" className="wf-btn wf-btn-ghost" disabled={busy} onClick={() => control('stop')} title="Close this run">Discard</button>
            <button type="button" className="wf-btn wf-btn-outline" disabled={busy} onClick={() => control('recover')} title="Get the unfinished steps ready again">Recover</button>
          </>}
          {r.status === 'paused' && <button type="button" className="wf-btn wf-btn-outline" disabled={busy} onClick={() => control('resume')}>Resume</button>}
          {['running', 'paused'].includes(r.status) && <button type="button" className="wf-btn wf-btn-ghost" disabled={busy} onClick={() => control('stop')}>Stop</button>}
          <button type="button" className="wf-btn wf-btn-primary" onClick={() => setOpen({ kind: 'run', id: r.id })}>Open</button>
        </span>
      </div>
    );
  };

  return (
    <div className="wf-home">
      <div className="wf-hero">
        <h1 className="wf-display">What should your team do?</h1>
        <p className="wf-small">Describe it in plain words. MAOF drafts the steps, and you stay in control.</p>
        <div className="wf-prompt">
          <textarea aria-label="Describe the work" rows={2} placeholder={DEMO_PROMPT} value={prompt} onChange={e => setPrompt(e.target.value)} />
          <div className="wf-prompt-row">
            {EXAMPLES.map(text => <button key={text} type="button" className="wf-example" onClick={() => setPrompt(text)}>{text}</button>)}
            {connected && planners.length > 0 && (
              <label className="wf-planner wf-push wf-small">Planner
                <select value={planner?.id ?? ''} onChange={e => setPlannerId(e.target.value)} disabled={planning}>
                  {planners.map(a => <option key={a.id} value={a.id}>{a.name}</option>)}
                </select>
              </label>
            )}
            <button type="button" className={`wf-btn wf-btn-primary${connected && planners.length ? '' : ' wf-push'}`} onClick={() => void generate()} disabled={planning}
              title={connected ? 'Your planner (supervisor) agent drafts the steps from this request' : 'Open the desktop app to plan with your agents; this opens the sample plan'}>
              {planning ? 'Planning…' : 'Generate plan'}
            </button>
          </div>
          {planning && <p className="wf-small wf-planning">{live ? `${planner?.name} is writing the plan. A local model on the CPU can take a minute or more.` : 'Demo mode: the plan is made by fixed rules (no model is called).'}</p>}
          {connected && !planners.length && <p className="wf-small wf-planning">To plan with your agents, mark one as a planner: Agents → edit an agent → tick “Planner (supervisor) agent”.</p>}
        </div>
        {connected && activeRuns.length > 0 && (
          <section className="wf-runs" aria-label="Active runs">
            <h2 className="wf-h3">Active runs</h2>
            {activeRuns.map(runRow)}
            {activeRuns.length > 0 && <p className="wf-small">Only one run works at a time. Finish, stop or discard this one to start another.</p>}
          </section>
        )}
        {connected && recentRuns.length > 0 && (
          <details className="wf-runs wf-runs-recent">
            <summary className="wf-h3">Recent runs</summary>
            {recentRuns.map(runRow)}
          </details>
        )}
        <div className="wf-row">
          <h2 className="wf-h3">Or start from a template</h2>
          {/* data-edit-workflow is handled by the classic editor, which owns every task field. */}
          <button type="button" className="wf-btn wf-btn-ghost wf-push" data-edit-workflow={connected ? 'new' : undefined}
            onClick={connected ? undefined : () => toast('Open the desktop app to create workflows.', true)}>Start blank</button>
        </div>
        <div className="wf-templates">
          {cards.map(card => (
            <button key={card.key} type="button" className="wf-template" data-workflow-card={card.key} onClick={card.open}>
              <span className="wf-template-name">{card.name}</span>
              <span className="wf-small">{card.detail}</span>
            </button>
          ))}
          {!cards.length && <p className="wf-small">{q ? `No workflows match “${query}”.` : 'No workflows yet. Start blank to create one.'}</p>}
        </div>
      </div>
    </div>
  );
}
