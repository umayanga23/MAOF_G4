import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { ArrowLeft, Clock, GitFork, Play, ShieldCheck, Sparkles, Wrench, X } from 'lucide-react';
import { ActivityFeed, DETAIL_LEVELS } from '../activity/ActivityFeed';
import { WorkingNow } from '../activity/ActivityPage';
import { useActivity } from '../activity/store';
import { invoke } from '@tauri-apps/api/core';
import { useWorkspace } from '../app/workspace';
import { loadToolServers } from '../tools/ToolsPage';
import type { Agent, Plan as SupervisorPlan, Run, Settings, Snapshot, Supervision, Task, ToolServer, Workflow } from '../types';
import { Canvas } from './Canvas';
import { DEMO_PLAN, useDemoRun } from './demo';
import { initials, kTokens, latestRun, planFromWorkflow, runView, type Plan, type RunView, type Step, type StepStatus } from './model';

const DEMO_AGENTS = ['Research Agent', 'Data Agent', 'Writer Agent', 'Reviewer Agent', 'Mailer Agent'];
const STATUS_LABEL: Record<StepStatus, string> = { planned: 'Planned', queued: 'Queued', running: 'Running', waiting: 'Waiting', approval: 'Needs approval', done: 'Done', failed: 'Failed', cancelled: 'Cancelled' };
const STATUS_TONE: Record<StepStatus, string> = { planned: 'idle', queued: 'queued', running: 'running', waiting: 'idle', approval: 'paused', done: 'completed', failed: 'failed', cancelled: 'idle' };
const RUN_TONE: Record<RunView['status'], [string, string]> = {
  running: ['running', 'Running'], paused: ['paused', 'Paused'], stopping: ['paused', 'Stopping'], interrupted: ['failed', 'Interrupted'],
  approval: ['paused', 'Needs approval'], completed: ['completed', 'Completed'], failed: ['failed', 'Failed'], cancelled: ['idle', 'Cancelled'],
};

export function Badge({ tone, children }: { tone: string; children: ReactNode }) {
  return <span className={`wf-badge tone-${tone}`}><span className="wf-dot" />{children}</span>;
}

/** A plan suggested by a planner (supervisor) agent, shown as an unsaved workflow. */
export type Supervised = { plan: SupervisorPlan; supervisor: string };
type Props = { demo?: boolean; workflow?: Workflow; supervised?: Supervised; prompt: string; onBack: () => void; /** Show this existing run. */ initialRunId?: string; onFindTool?: (query: string) => void; /** Ask the planner again, for example after adding a tool. */ onReplan?: () => void; planning?: boolean };

const ACTION_LABEL: Record<string, string> = { ask_user: 'Asked you', continue: 'Continue', retry: 'Retry', reassign: 'Reassign', add_task: 'Added a task', finish: 'Finish', abort: 'Abort' };

function workflowFromPlan(s: Supervised): Workflow {
  return {
    id: `plan-${s.plan.supervisor_id}`,
    name: `Planned by ${s.supervisor}`,
    tasks: s.plan.tasks.map(t => ({
      id: t.id, name: t.name, agent_id: t.agent_id, assignment: 'manual', required_capabilities: [], dependencies: t.dependencies,
      steps: 1, publish_report: false, fail_once: false, release_after_ms: 0, resource_plan: [], document_id: null, instructions: t.instructions, retry_limit: t.retry_limit ?? null,
    })),
  };
}

export function PlanView({ demo, workflow: saved_, supervised, prompt, onBack, initialRunId, onFindTool, onReplan, planning }: Props) {
  const { snapshot, send, busy } = useWorkspace();
  const planned = useMemo(() => (supervised ? workflowFromPlan(supervised) : undefined), [supervised]);
  const workflow = saved_ ?? planned;
  const [runId, setRunId] = useState<string | undefined>(initialRunId);
  const [mode, setMode] = useState<'plan' | 'canvas'>('plan');
  const [draft, setDraft] = useState<Workflow | undefined>(workflow);
  const [selected, setSelected] = useState<string>();
  const [showRun, setShowRun] = useState(!!initialRunId);
  const [panel, setPanel] = useState<'talk' | 'details'>('talk');
  const [now, setNow] = useState(Date.now());
  const demoRun = useDemoRun();

  // Pick up engine changes (e.g. the full editor) unless there are unsaved edits here.
  const saved = JSON.stringify(workflow);
  // A suggested plan is never saved: edits go straight into the run.
  const dirty = !supervised && !!draft && JSON.stringify(draft) !== saved;
  useEffect(() => { if (!dirty) setDraft(workflow); }, [saved]); // eslint-disable-line react-hooks/exhaustive-deps

  const settings = snapshot?.workspace.settings;
  const agents = snapshot?.workspace.agents ?? [];
  const run: Run | undefined = supervised || runId
    ? snapshot?.workspace.runs.find(r => r.id === runId)
    : workflow && snapshot ? latestRun(snapshot.workspace.runs, workflow) : undefined;
  // While a supervised run is shown, draw its live tasks: the supervisor may reassign or add steps.
  const shown: Workflow | undefined = supervised && run && draft
    ? { ...draft, tasks: run.tasks.map(t => ({ ...t.definition, agent_id: t.agent.id })) }
    : draft;
  const plan: Plan = useMemo(() => {
    if (demo || !shown || !settings) return DEMO_PLAN;
    const p = planFromWorkflow(shown, agents, settings, snapshot?.workspace.documents ?? []);
    if (!supervised) return p;
    return {
      ...p,
      subtitle: supervised.plan.summary || p.subtitle,
      trigger: { title: 'Your request', subtitle: prompt.length > 140 ? `${prompt.slice(0, 140)}…` : prompt },
    };
  }, [demo, shown, settings, agents, snapshot?.workspace.documents, supervised, prompt]);
  const engineRun = run ? runView(run, now, c => void send(c)) : undefined;
  const view = demo ? demoRun.view : engineRun && (engineRun.active || showRun) ? engineRun : undefined;
  useEffect(() => {
    if (!view?.active) return;
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [view?.active]);

  const steps = plan.stages.flatMap(s => s.steps);
  const current = steps.find(s => s.id === selected) ?? steps.find(s => s.instructions) ?? steps[0];
  const [tone, label] = view ? RUN_TONE[view.status] : ['idle', 'Draft'];

  const planned_ = (id: string) => supervised?.plan.tasks.find(p => p.id === id);
  const start = async () => {
    if (demo) { demoRun.start(); return; }
    if (supervised && draft) {
      const before = new Set(snapshot?.workspace.runs.map(r => r.id));
      const plan: SupervisorPlan = {
        ...supervised.plan,
        tasks: draft.tasks.map(t => ({ id: t.id, name: t.name, agent_id: t.agent_id, instructions: t.instructions ?? '', dependencies: t.dependencies, retry_limit: t.retry_limit ?? null, uses_pc: !!planned_(t.id)?.uses_pc, tool: planned_(t.id)?.tool ?? null })),
      };
      if (!(await send({ type: 'launch_plan', plan, prompt }))) return;
      const runs = await invoke<Snapshot>('snapshot').then(s => s.workspace.runs).catch(() => [] as Run[]);
      const started = runs.filter(r => !before.has(r.id) && r.supervision).sort((a, b) => b.started_at - a.started_at)[0];
      if (started) { setRunId(started.id); setShowRun(true); }
      return;
    }
    if (!workflow) return;
    if (await send({ type: 'launch', workflow_id: workflow.id, prompt: prompt.trim() || `Run the “${workflow.name}” workflow.` })) setShowRun(true);
  };
  const stop = () => (demo ? demoRun.stop() : run && void send({ type: 'control', run_id: run.id, action: 'stop' }));
  const save = () => { if (draft) void send({ type: 'save_workflow', workflow: draft }); };
  const updateTask = (id: string, change: Partial<Task>) => setDraft(d => d && { ...d, tasks: d.tasks.map(t => (t.id === id ? { ...t, ...change } : t)) });
  // Steps the planner says must act on the PC, given to an agent that cannot.
  const toolsOf = (agentId: string) => agents.find(a => a.id === agentId)?.tools ?? [];
  const needsPc = !view && supervised && draft
    ? draft.tasks.filter(t => planned_(t.id)?.uses_pc && !planned_(t.id)?.tool && !toolsOf(t.agent_id).some(x => !x.startsWith('mcp:')))
    : [];
  const needsTool = !view && supervised && draft
    ? draft.tasks.filter(t => { const tool = planned_(t.id)?.tool; return tool && !toolsOf(t.agent_id).includes(tool); })
    : [];
  const stuck = (needsPc.length > 0 || needsTool.length > 0) && settings?.mode !== 'demo';
  // Tools the planner misses. One that is already installed only has to be given to an agent.
  const missing = !view && settings?.mode !== 'demo' ? supervised?.plan.missing_tools ?? [] : [];
  const [servers, setServers] = useState<ToolServer[]>([]);
  const agentTools = agents.map(a => `${a.id}:${a.tools?.join() ?? ''}`).join('|');
  useEffect(() => { if (missing.length || needsTool.length) void loadToolServers().then(setServers).catch(() => setServers([])); }, [missing.length, needsTool.length, agentTools]);
  const installed = (term: string) => servers.find(s => s.enabled && term.split(' ').some(w => w.length > 2 && `${s.id} ${s.name} ${s.registry_name}`.toLowerCase().includes(w)));
  const giveTool = async (server: string, agentId: string) => {
    const a = agents.find(x => x.id === agentId);
    if (a) await send({ type: 'save_agent', agent: { ...a, tools: [...(a.tools ?? []).filter(t => t !== server), server] } });
  };
  // Only one run can be open: offer to clear the old one here instead of refusing.
  const blocker = !demo && !view ? snapshot?.workspace.runs.find(r => !['completed', 'failed', 'cancelled'].includes(r.status)) : undefined;
  const [clearing, setClearing] = useState(false);
  const replaceBlocker = async () => {
    if (!blocker) return;
    setClearing(true);
    try {
      if (!(await send({ type: 'control', run_id: blocker.id, action: 'stop' }))) return;
      // An agent in the middle of a reply is given a moment to end.
      for (let i = 0; i < 40; i++) {
        const runs = await invoke<Snapshot>('snapshot').then(s => s.workspace.runs).catch(() => undefined);
        const old = runs?.find(r => r.id === blocker.id);
        if (runs && (!old || ['completed', 'failed', 'cancelled'].includes(old.status))) { await start(); return; }
        await new Promise(done => window.setTimeout(done, 500));
      }
    } finally { setClearing(false); }
  };
  const allowPc = (agentId: string) => {
    const a = agents.find(x => x.id === agentId);
    if (a) void send({ type: 'save_agent', agent: { ...a, tools: [...(a.tools ?? []), 'desktop'] } });
  };

  return (
    <div className="wf-page">
      <div className="wf-header">
        <button type="button" className="mx-icon-btn" onClick={onBack} aria-label="Back to workflows" title="Back to workflows"><ArrowLeft size={20} strokeWidth={1.5} /></button>
        <div className="wf-title">
          <div className="wf-title-row"><h1 className="wf-h1">{plan.name}</h1><Badge tone={tone}>{label}</Badge>{plan.demo && <span className="wf-demo-tag">Demo data</span>}{supervised?.plan.rule_based && <span className="wf-demo-tag">Demo rules · no model</span>}</div>
          <p className="wf-small">{plan.subtitle}</p>
        </div>
        <div className="wf-segmented" role="tablist" aria-label="View">
          <button type="button" role="tab" aria-selected={mode === 'plan'} onClick={() => setMode('plan')}>Plan</button>
          <button type="button" role="tab" aria-selected={mode === 'canvas'} onClick={() => setMode('canvas')}>Canvas</button>
        </div>
        {!supervised && <button type="button" className="wf-btn wf-btn-outline" onClick={save} disabled={demo || !dirty || busy}>Save</button>}
        {!view && <button type="button" className="wf-btn wf-btn-primary" onClick={() => void start()} disabled={busy || clearing || !!blocker || plan.valid !== true || dirty || stuck} title={blocker ? 'Another run is still open' : dirty ? 'Save your changes before running' : needsPc.length ? 'A PC step has no agent that can operate the PC' : needsTool.length ? 'A step has no agent with the tool it needs' : undefined}>Run</button>}
      </div>

      {blocker && (
        <section className="wf-approval" role="alert">
          <Clock size={20} strokeWidth={1.5} className="wf-approval-icon" />
          <div className="wf-grow">
            <strong>{blocker.status === 'stopping' ? 'The earlier run is stopping' : 'An earlier run is still open'}</strong>
            <p className="wf-small">
              “{blocker.prompt.length > 100 ? `${blocker.prompt.slice(0, 100)}…` : blocker.prompt}” {blocker.status === 'interrupted' ? 'was interrupted when the app closed' : blocker.status === 'paused' ? 'is paused' : blocker.status === 'stopping' ? 'is waiting for an agent to finish its reply' : 'is still working'}. Only one run can be open at a time.
            </p>
          </div>
          {blocker.status !== 'stopping' && (
            <button type="button" className="wf-btn wf-btn-primary" disabled={busy || clearing || plan.valid !== true || dirty || stuck} onClick={() => void replaceBlocker()}>
              {clearing ? 'Closing it…' : blocker.status === 'running' ? 'Stop it and run this' : 'Discard it and run this'}
            </button>
          )}
        </section>
      )}
      {needsPc.length > 0 && settings?.mode !== 'demo' && (
        <section className="wf-approval" role="alert">
          <ShieldCheck size={20} strokeWidth={1.5} className="wf-approval-icon" />
          <div className="wf-grow">
            <strong>{needsPc.length === 1 ? 'A step needs to operate this PC' : `${needsPc.length} steps need to operate this PC`}</strong>
            <p className="wf-small">
              {needsPc.map(t => `“${t.name}” → ${agents.find(a => a.id === t.agent_id)?.name ?? t.agent_id}`).join(' · ')}.
              {' '}That agent cannot use desktop tools, so it could only reply with text. Allow it, or pick another agent for the step.
            </p>
          </div>
          {[...new Set(needsPc.map(t => t.agent_id))].map(id => (
            <button key={id} type="button" className="wf-btn wf-btn-primary" disabled={busy} onClick={() => allowPc(id)}>
              Allow {agents.find(a => a.id === id)?.name ?? 'agent'} to operate the PC
            </button>
          ))}
        </section>
      )}
      {needsTool.length > 0 && settings?.mode !== 'demo' && needsTool.map(t => {
        const tool = planned_(t.id)!.tool!;
        const label = servers.find(s => `mcp:${s.id}` === tool)?.name ?? tool.slice(4);
        const who = agents.find(a => a.id === t.agent_id)?.name ?? 'That agent';
        return (
          <section key={t.id} className="wf-approval wf-slim" role="alert">
            <Wrench size={20} strokeWidth={1.5} className="wf-approval-icon" />
            <div className="wf-grow"><strong>{who} needs the {label} tool</strong><p className="wf-small">“{t.name}” works with {label}. Give it to {who}, or pick an agent that has it.</p></div>
            <button type="button" className="wf-btn wf-btn-primary" disabled={busy} onClick={() => void giveTool(tool, t.agent_id)}>Give {who} this tool</button>
          </section>
        );
      })}
      {missing.map(term => {
        const have = installed(term);
        const given = !!have && agents.some(a => a.tools?.includes(`mcp:${have.id}`));
        // Already part of this plan, under another name.
        if (have && supervised?.plan.tasks.some(t => t.tool === `mcp:${have.id}`)) return null;
        return (
          <section key={term} className="wf-approval wf-slim">
            <Wrench size={20} strokeWidth={1.5} className="wf-approval-icon" />
            <div className="wf-grow">
              <strong>{have ? `${have.name} is installed${given ? ' and ready' : ', but no agent has it'}` : `This would work better with a ${term} tool`}</strong>
              <p className="wf-small">{given ? 'Plan again so the planner can use it.' : have ? 'Choose who may use it on the Tools page, then plan again.' : 'You do not have one yet. Look for one, then plan again. You can also run the plan as it is.'}</p>
            </div>
            {!given && onFindTool && <button type="button" className="wf-btn wf-btn-outline" onClick={() => onFindTool(have ? '' : term)}>{have ? 'Choose agents' : 'Find a tool'}</button>}
            {onReplan && <button type="button" className={`wf-btn ${given ? 'wf-btn-primary' : 'wf-btn-ghost'}`} disabled={planning} onClick={onReplan}>{planning ? 'Planning…' : 'Plan again'}</button>}
          </section>
        );
      })}
      {plan.demo && <p className="wf-demo-note">Sample plan from the design. Schedules, decisions, e-mail and HTTP steps are not in the engine yet, so its run is simulated here and calls no agents.</p>}

      {view ? (
        <>
          <section className="wf-card wf-progress">
            <div className="wf-row">
              <strong>{view.title}</strong>
              <span className="wf-small">{view.detail}</span>
              {view.active && run?.status === 'interrupted' && !demo
                ? <span className="wf-push wf-row-tight">
                    <button type="button" className="wf-btn wf-btn-outline" disabled={busy} title="Close this run. Nothing more is sent to the agents." onClick={() => void send({ type: 'control', run_id: run.id, action: 'stop' })}>Discard</button>
                    <button type="button" className="wf-btn wf-btn-primary" disabled={busy} title="Get the unfinished steps ready again; then press Resume" onClick={() => void send({ type: 'control', run_id: run.id, action: 'recover' })}>Recover</button>
                  </span>
                : view.active && run?.status === 'paused' && !demo
                ? <span className="wf-push wf-row-tight">
                    <button type="button" className="wf-btn wf-btn-danger" onClick={stop}>Stop</button>
                    <button type="button" className="wf-btn wf-btn-primary" disabled={busy} onClick={() => void send({ type: 'control', run_id: run.id, action: 'resume' })}>Resume</button>
                  </span>
                : view.active
                ? <button type="button" className="wf-btn wf-btn-danger wf-push" onClick={stop}>Stop</button>
                : <span className="wf-push wf-row-tight">
                    {!demo && <button type="button" className="wf-btn wf-btn-ghost" onClick={() => { setShowRun(false); setRunId(undefined); }}>Back to plan</button>}
                    <button type="button" className="wf-btn wf-btn-outline" onClick={() => (demo ? demoRun.start() : void start())}>Run again</button>
                  </span>}
            </div>
            <div className="wf-bar"><div className={`wf-bar-fill tone-${view.status === 'completed' ? 'completed' : view.status === 'failed' ? 'failed' : 'running'}`} style={{ width: `${Math.round(view.progress * 100)}%` }} /></div>
          </section>
          {run?.supervision?.question && <QuestionCard run={run} busy={busy} onAnswer={answer => send({ type: 'answer_supervisor', run_id: run.id, answer })} />}
          {view.approvals.map(a => (
            <section key={a.key} className="wf-approval" role="alert">
              <ShieldCheck size={20} strokeWidth={1.5} className="wf-approval-icon" />
              <div><strong>{a.title}</strong><p className="wf-small">{a.detail}</p></div>
              <button type="button" className="wf-btn wf-btn-danger wf-push" onClick={a.reject} disabled={busy}>Reject</button>
              <button type="button" className="wf-btn wf-btn-primary" onClick={a.approve} disabled={busy}>{a.approveLabel}</button>
            </section>
          ))}
        </>
      ) : (
        <Preflight plan={plan} lastRun={supervised ? undefined : engineRun} onShowRun={() => setShowRun(true)} />
      )}

      {view && run?.supervision?.final_answer && (
        <section className="wf-card wf-answer">
          <div className="wf-row"><Sparkles size={16} strokeWidth={1.75} /><strong>Final answer</strong><span className="wf-small">from {run.supervision.supervisor.name}</span></div>
          <div className="wf-answer-text">{run.supervision.final_answer}</div>
        </section>
      )}

      <div className="wf-body">
        <div className="wf-main">
          {mode === 'plan'
            ? <Timeline plan={plan} run={view} selected={view ? undefined : current?.id} onSelect={setSelected} />
            : <Canvas plan={plan} run={view} selected={view ? undefined : current?.id} onSelect={setSelected} />}
        </div>
        <aside className={`wf-card wf-inspector${view && run && !demo && panel === 'talk' ? ' wide' : ''}`}>
          {view && run && !demo ? (
            <>
              <div className="wf-segmented wf-panel-tabs" role="tablist" aria-label="Run panel">
                <button type="button" role="tab" aria-selected={panel === 'talk'} onClick={() => setPanel('talk')}>Conversation</button>
                <button type="button" role="tab" aria-selected={panel === 'details'} onClick={() => setPanel('details')}>{run.supervision ? 'Supervisor' : 'Run log'}</button>
              </div>
              {panel === 'talk'
                ? <RunConversation runId={run.id} />
                : run.supervision
                ? <SupervisorPanel supervision={run.supervision} run={run} log={view.log} />
                : <div className="wf-log">{view.log.length ? view.log.map((line, i) => <p key={i}>{line}</p>) : <p>Waiting for the first event…</p>}</div>}
            </>
          ) : view ? (
            <>
              <h2 className="wf-inspector-head">Run log</h2>
              <div className="wf-log">{view.log.length ? view.log.map((line, i) => <p key={i}>{line}</p>) : <p>Waiting for the first event…</p>}</div>
            </>
          ) : current ? (
            <>
              <h2 className="wf-inspector-head">Step details</h2>
              <Inspector key={current.id} step={current} plan={plan} workflow={draft} agents={agents} settings={settings} dirty={dirty} supervised={!!supervised}
                onChange={change => updateTask(current.id, change)} onDiscard={() => setDraft(workflow)} />
            </>
          ) : <p className="wf-small wf-pad">This workflow has no steps yet.</p>}
        </aside>
      </div>
    </div>
  );
}

function Preflight({ plan, lastRun, onShowRun }: { plan: Plan; lastRun?: RunView; onShowRun: () => void }) {
  const groups = plan.stages.filter(s => s.steps.length > 1).length;
  const count = plan.stages.reduce((n, s) => n + s.steps.length, 0);
  return (
    <div className="wf-pills">
      <span className={`wf-pill ${plan.valid === true ? 'tone-running' : 'tone-failed'}`}>{plan.valid === true ? '✓ Valid' : `✕ ${plan.valid}`}</span>
      <span className="wf-pill">{count} steps · {groups} parallel group{groups === 1 ? '' : 's'}</span>
      <span className="wf-pill">~{kTokens(plan.tokens)} tokens ({Math.round((plan.tokens / plan.budget) * 100)}% of {kTokens(plan.budget)} budget)</span>
      {plan.duration && <span className="wf-pill"><Clock size={12} strokeWidth={2} />{plan.duration}</span>}
      {plan.approvalGates > 0 && <span className="wf-pill tone-paused">{plan.approvalGates} approval gate{plan.approvalGates === 1 ? '' : 's'}</span>}
      {lastRun && <button type="button" className="wf-pill wf-pill-link" onClick={onShowRun}>Last run: {RUN_TONE[lastRun.status][1]} · view</button>}
    </div>
  );
}

function railTone(step: Step | undefined, status: StepStatus | undefined, group = false) {
  if (status === 'done') return 'filled-completed';
  if (status === 'approval') return 'paused';
  if (status === 'running') return 'running';
  if (status === 'failed') return 'failed';
  if (group) return 'queued';
  return step?.kind === 'decision' ? 'paused' : 'brand';
}

function Timeline({ plan, run, selected, onSelect }: { plan: Plan; run?: RunView; selected?: string; onSelect: (id: string) => void }) {
  const rows: ReactNode[] = [];
  const statusOf = (id: string) => run?.steps[id];
  const triggerDone = !!run;
  rows.push(
    <Row key="trigger" glyph={<Play size={11} strokeWidth={2.5} />} tone={triggerDone ? 'filled-completed' : 'brand'} last={!plan.stages.length}>
      <div className="wf-step wf-trigger">
        <div className="wf-icon tone-brand"><Clock size={16} strokeWidth={1.75} /></div>
        <div className="wf-step-name"><strong>{plan.trigger.title}</strong><span className="wf-small">{plan.trigger.subtitle}</span></div>
        {run && <Badge tone="completed">Done</Badge>}
      </div>
    </Row>,
  );
  plan.stages.forEach((stage, i) => {
    const last = i === plan.stages.length - 1;
    if (stage.steps.length > 1) {
      const statuses = stage.steps.map(s => statusOf(s.id));
      const groupStatus = statuses.every(s => s === 'done') ? 'done' : statuses.find(s => s && s !== 'planned');
      rows.push(
        <Row key={stage.id} glyph="=" tone={railTone(undefined, groupStatus, true)} last={last}>
          <div className="wf-group">
            <div className="wf-group-head"><strong>{stage.title}</strong><span className="wf-small">Runs at the same time ({stage.steps.length})</span></div>
            {stage.steps.map(step => <StepCard key={step.id} step={step} status={statusOf(step.id)} selected={selected === step.id} onSelect={onSelect} />)}
          </div>
        </Row>,
      );
    } else {
      const step = stage.steps[0]!;
      rows.push(
        <Row key={stage.id} glyph={step.kind === 'decision' ? '?' : step.owner[0]?.toUpperCase()} tone={railTone(step, statusOf(step.id))} last={last}>
          <StepCard step={step} status={statusOf(step.id)} selected={selected === step.id} onSelect={onSelect} />
        </Row>,
      );
    }
  });
  return <div className="wf-timeline">{rows}</div>;
}

function Row({ glyph, tone, last, children }: { glyph: ReactNode; tone: string; last: boolean; children: ReactNode }) {
  return (
    <div className="wf-tl-row">
      <div className="wf-rail"><div className={`wf-node rail-${tone}`}>{glyph}</div>{!last && <div className="wf-rail-line" />}</div>
      <div className="wf-tl-body">{children}</div>
    </div>
  );
}

function StepCard({ step, status, selected, onSelect }: { step: Step; status?: StepStatus; selected: boolean; onSelect: (id: string) => void }) {
  const inRun = status && status !== 'planned';
  return (
    <div className={`wf-step${selected ? ' selected' : ''}${status === 'approval' ? ' attention' : ''}`} role="button" tabIndex={0} aria-pressed={selected}
      data-step={step.id} onClick={() => onSelect(step.id)} onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onSelect(step.id); } }}>
      <div className="wf-step-head">
        {step.kind === 'decision' ? <div className="wf-icon tone-paused"><GitFork size={16} strokeWidth={1.75} /></div> : <div className="wf-avatar">{initials(step.owner)}</div>}
        <div className="wf-step-name"><strong>{step.title}</strong><span className="wf-small">{step.owner}</span></div>
        {inRun ? <Badge tone={STATUS_TONE[status]}>{STATUS_LABEL[status]}</Badge> : step.estimate && <span className="wf-small">{step.estimate}</span>}
      </div>
      {step.instructions && !inRun && <p className="wf-instructions">{step.instructions}</p>}
      {step.chips.length > 0 && <div className="wf-chips">{step.chips.map(c => <span key={c.label} className={`wf-chip${c.tone ? ` tone-${c.tone === 'success' ? 'running' : 'paused'}` : ''}`}>{c.label}</span>)}</div>}
    </div>
  );
}

type InspectorProps = { step: Step; plan: Plan; workflow?: Workflow; agents: Agent[]; settings?: Settings; dirty: boolean; supervised?: boolean; onChange: (c: Partial<Task>) => void; onDiscard: () => void };

function Inspector({ step, plan, workflow, agents, settings, dirty, supervised, onChange, onDiscard }: InspectorProps) {
  const task = workflow?.tasks.find(t => t.id === step.id);
  const [askFirst, setAskFirst] = useState(step.chips.some(c => c.label === 'Asks you first'));
  const nameOf = (id: string) => workflow?.tasks.find(t => t.id === id)?.name ?? id;
  const candidates = workflow?.tasks.filter(t => t.id !== step.id && !task?.dependencies.includes(t.id)) ?? [];
  const demoInputs = plan.stages.filter(s => s.steps.some(st => step.dependencies.includes(st.id))).map(s => s.title ?? s.steps[0]!.title);

  if (!task) {
    // Demo plan: every field is interactive but nothing is stored.
    return (
      <div className="wf-fields">
        <label className="wf-field">Name<input defaultValue={step.title} /></label>
        <label className="wf-field">Agent
          <select defaultValue={step.kind === 'decision' ? '' : step.owner} disabled={step.kind === 'decision'}>
            {step.kind === 'decision' && <option value="">Rule (no agent)</option>}
            {DEMO_AGENTS.map(a => <option key={a}>{a}</option>)}
          </select>
        </label>
        <label className="wf-field">What should it do?<textarea rows={3} defaultValue={step.instructions ?? ''} placeholder="Describe this step in plain words." /></label>
        <div className="wf-field">Gets input from
          <div className="wf-chips">{(demoInputs.length ? demoInputs : ['Trigger']).map(n => <span key={n} className="wf-chip">{n}</span>)}<button type="button" className="wf-chip wf-chip-btn">+ Add</button></div>
        </div>
        <Toggle label="Ask me before this step" hint="Pauses the run until you approve." checked={askFirst} onChange={setAskFirst} />
        <label className="wf-field">If it fails
          <select defaultValue="retry2"><option value="retry2">Retry 2 times, then stop</option><option value="retry1">Retry once, then stop</option><option value="stop">Stop the run</option><option value="skip">Skip this step</option></select>
        </label>
      </div>
    );
  }

  const capability = task.assignment === 'capabilities';
  const agentOf = agents.find(a => a.id === task.agent_id);
  return (
    <div className="wf-fields">
      <label className="wf-field">Name<input value={task.name} maxLength={100} onChange={e => onChange({ name: e.target.value })} /></label>
      <label className="wf-field">Agent
        <select value={capability ? '' : task.agent_id} disabled={capability} onChange={e => onChange({ agent_id: e.target.value })}>
          {capability && <option value="">Chosen by capabilities: {task.required_capabilities.join(', ')}</option>}
          {agents.map(a => <option key={a.id} value={a.id}>{a.name}</option>)}
        </select>
      </label>
      <label className="wf-field">What should it do?
        <textarea rows={4} maxLength={4000} value={task.instructions ?? ''} onChange={e => onChange({ instructions: e.target.value })}
          placeholder="Optional. Sent to the agent with the run prompt; otherwise it follows its own instructions." />
      </label>
      <div className="wf-field">Gets input from
        <div className="wf-chips">
          {task.dependencies.length === 0 && <span className="wf-chip">Run prompt</span>}
          {task.dependencies.map(d => (
            <span key={d} className="wf-chip">{nameOf(d)}
              <button type="button" className="wf-chip-x" aria-label={`Remove ${nameOf(d)}`} onClick={() => onChange({ dependencies: task.dependencies.filter(x => x !== d) })}><X size={12} strokeWidth={2} /></button>
            </span>
          ))}
          {candidates.length > 0 && (
            <select className="wf-chip wf-chip-btn" aria-label="Add an input" value="" onChange={e => e.target.value && onChange({ dependencies: [...task.dependencies, e.target.value] })}>
              <option value="">+ Add</option>
              {candidates.map(t => <option key={t.id} value={t.id}>{t.name}</option>)}
            </select>
          )}
        </div>
      </div>
      <Toggle label="Ask me before this step" hint="Not per step yet: an agent's report permission decides this." checked={step.chips.some(c => c.label === 'Asks you first')} disabled onChange={() => {}} />
      <label className="wf-field">Retry limit
        <input type="number" min={0} max={10} value={task.retry_limit ?? ''} placeholder={`Agent's default${agentOf?.retry_limit != null ? ` (${agentOf.retry_limit})` : ''}`}
          onChange={e => onChange({ retry_limit: e.target.value === '' ? null : Math.max(0, Math.min(10, Number(e.target.value))) })} />
        <span className="wf-small">How many times this step may be redone (after an error, or when the supervisor asks). Empty uses the agent's setting.</span>
      </label>
      <label className="wf-field">If it fails
        {supervised
          ? <select disabled value="sv"><option value="sv">The supervisor decides (retry, reassign or stop)</option></select>
          : <select disabled value="ws"><option value="ws">{retryLabel(settings?.max_retries ?? 0)} (workspace setting)</option></select>}
      </label>
      {!supervised && <div className="wf-inspector-actions">
        {dirty && <button type="button" className="wf-btn wf-btn-ghost" onClick={onDiscard}>Discard changes</button>}
        <button type="button" className="wf-btn wf-btn-outline wf-push" data-edit-workflow={dirty ? undefined : workflow!.id} disabled={dirty} title={dirty ? 'Save or discard your changes first' : 'Every task field, including capabilities, timing and documents'}>Open full editor</button>
      </div>}
    </div>
  );
}

function retryLabel(n: number) {
  return n === 0 ? 'Stop the run' : `Retry ${n === 1 ? 'once' : `${n} times`}, then stop`;
}

function Toggle({ label, hint, checked, disabled, onChange }: { label: string; hint: string; checked: boolean; disabled?: boolean; onChange: (v: boolean) => void }) {
  return (
    <div className="wf-toggle-row">
      <div><strong>{label}</strong><p className="wf-small">{hint}</p></div>
      <button type="button" role="switch" aria-checked={checked} aria-label={label} className="wf-toggle" disabled={disabled} onClick={() => onChange(!checked)}><span /></button>
    </div>
  );
}

/** This run's activity: who asked whom, what they answered, what the PC did. */
function RunConversation({ runId }: { runId: string }) {
  const { entries } = useActivity();
  const [all, setAll] = useState(false);
  const levels = DETAIL_LEVELS[all ? 'everything' : 'important']!;
  const mine = useMemo(() => entries.filter(e => e.run_id === runId && levels.includes(e.level)), [entries, runId, levels]);
  return (
    <div className="wf-talk">
      <WorkingNow runId={runId} />
      <div className="ac-run-tools">
        <label><input type="checkbox" checked={all} onChange={e => setAll(e.target.checked)} />Show technical details</label>
      </div>
      <ActivityFeed className="ac-run-feed" entries={mine} showRun={false}
        empty="No messages yet. When the first step starts, you will see who was asked to do what — and their answers — here." />
    </div>
  );
}

/** What the supervisor received (status reports) and decided, newest first. */
function SupervisorPanel({ supervision: s, run, log }: { supervision: Supervision; run: Run; log: string[] }) {
  const name = (id: string | null) => (id ? s.team.find(a => a.id === id)?.name ?? id : '');
  return (
    <>
      <h2 className="wf-inspector-head">Supervisor · {s.supervisor.name}</h2>
      <div className="wf-sv">
        <p className="wf-small">
          {s.attempt_id ? 'Reviewing the latest results…' : s.outcome ? (s.outcome === 'finished' ? 'Finished the run.' : 'Stopped the run.') : 'Waiting for the next result.'}
          {' '}{s.reviews} review{s.reviews === 1 ? '' : 's'}{s.tokens ? ` · ${s.tokens} tokens` : ''}
        </p>
        {s.last_error && <p className="wf-sv-error">Last supervisor error: {s.last_error}</p>}
        {[...s.decisions].reverse().map((d, i) => (
          <div key={i} className={`wf-sv-decision tone-${d.action === 'abort' ? 'failed' : d.action === 'finish' ? 'completed' : d.action === 'continue' ? 'idle' : 'paused'}`}>
            <div className="wf-row-tight">
              <strong>{ACTION_LABEL[d.action] ?? d.action}</strong>
              {d.task_id && <span className="wf-chip">{run.tasks.find(t => t.definition.id === d.task_id)?.definition.name ?? d.task_id}</span>}
              {d.agent_id && <span className="wf-small">→ {name(d.agent_id)}</span>}
              {d.rule_based && <span className="wf-chip">fixed rule</span>}
            </div>
            {d.reports.length > 0 && <p className="wf-small">Reports: {d.reports.join(' · ')}</p>}
            <p>{d.reason}</p>
          </div>
        ))}
        {!s.decisions.length && <p className="wf-small">No results yet. Each finished or failed step is reported to the supervisor, which decides what happens next.</p>}
        {run.tasks.some(t => t.tool_loop?.calls.length || t.tool_loop?.pending) && (
          <details className="wf-sv-outputs" open>
            <summary>Tool actions</summary>
            {run.tasks.filter(t => t.tool_loop?.calls.length || t.tool_loop?.pending).map(t => (
              <div key={t.definition.id} className="wf-tools">
                <strong>{t.definition.name}</strong><span className="wf-small"> · {t.agent.name}</span>
                {[...(t.tool_loop?.calls ?? []), ...(t.tool_loop?.pending ? [t.tool_loop.pending] : [])].map((c, n) => (
                  <details key={c.id + n} className={`wf-tool tone-${TOOL_TONE[c.status]}`}>
                    <summary><span className="wf-chip">{TOOL_LABEL[c.status]}</span> <code>{c.tool}</code> {c.thought && <span className="wf-small">— {c.thought}</span>}</summary>
                    <pre>{c.arguments}</pre>
                    {c.result && <pre>{c.result}</pre>}
                  </details>
                ))}
              </div>
            ))}
          </details>
        )}
        {run.tasks.some(t => t.output) && (
          <details className="wf-sv-outputs">
            <summary>Step outputs</summary>
            {run.tasks.filter(t => t.output).map(t => (
              <div key={t.definition.id}><strong>{t.definition.name}</strong><span className="wf-small"> · {t.agent.name}</span><pre>{t.output}</pre></div>
            ))}
          </details>
        )}
        <details className="wf-sv-outputs">
          <summary>Run log</summary>
          <div className="wf-log">{log.map((line, i) => <p key={i}>{line}</p>)}</div>
        </details>
      </div>
    </>
  );
}

const TOOL_LABEL: Record<string, string> = { awaiting_approval: 'Needs you', approved: 'Running', rejected: 'Rejected', succeeded: 'Done', failed: 'Failed' };
const TOOL_TONE: Record<string, string> = { awaiting_approval: 'paused', approved: 'running', rejected: 'idle', succeeded: 'completed', failed: 'failed' };

/** The supervisor paused the run to ask the user something. */
function QuestionCard({ run, busy, onAnswer }: { run: Run; busy: boolean; onAnswer: (answer: string) => void }) {
  const [text, setText] = useState('');
  const submit = () => { if (text.trim()) { onAnswer(text.trim()); setText(''); } };
  return (
    <section className="wf-approval wf-question" role="alert">
      <Sparkles size={20} strokeWidth={1.5} className="wf-approval-icon" />
      <div className="wf-grow">
        <strong>{run.supervision!.supervisor.name} needs your decision</strong>
        <p>{run.supervision!.question}</p>
        <div className="wf-row-tight">
          <input className="wf-input wf-grow" value={text} maxLength={4000} placeholder="Your answer…" onChange={e => setText(e.target.value)} onKeyDown={e => { if (e.key === 'Enter') submit(); }} />
          <button type="button" className="wf-btn wf-btn-primary" onClick={submit} disabled={busy || !text.trim()}>Send answer</button>
        </div>
      </div>
    </section>
  );
}
