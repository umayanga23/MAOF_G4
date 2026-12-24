import { useEffect, useLayoutEffect, useRef, useState, type ComponentType } from 'react';
import { Brain, CircleCheck, CirclePlay, CircleX, GitFork, Hourglass, Info, MessageSquare, ShieldQuestion, TriangleAlert, Wrench } from 'lucide-react';
import type { ActivityEntry, Kind, Level } from './store';
import './activity.css';

type Icon = ComponentType<{ size?: number; strokeWidth?: number }>;
const KIND_ICON: Record<Kind, Icon> = {
  message: MessageSquare, thinking: Brain, tool: Wrench, decision: GitFork,
  question: ShieldQuestion, waiting: Hourglass, run: CirclePlay, system: Info,
};
const KIND_LABEL: Record<Kind, string> = {
  message: 'Message', thinking: 'Thinking', tool: 'Tool action', decision: 'Decision',
  question: 'Needs you', waiting: 'Waiting', run: 'Run', system: 'App',
};
export const LEVEL_LABEL: Record<Level, string> = { debug: 'Detail', info: 'Info', success: 'Done', warning: 'Heads-up', error: 'Problem' };
const LEVEL_ICON: Partial<Record<Level, Icon>> = { success: CircleCheck, warning: TriangleAlert, error: CircleX };

/** A stable, friendly colour for each name. */
function hue(name: string) {
  let h = 0;
  for (const c of name) h = (h * 31 + c.charCodeAt(0)) % 360;
  return h;
}

export function Avatar({ name, size = 32 }: { name: string; size?: number }) {
  const special = name === 'You' ? 'you' : name.startsWith('MAOF') ? 'app' : '';
  const letters = special === 'app' ? 'M' : name.split(/\s+/).map(w => w[0]).join('').slice(0, 2).toUpperCase();
  return (
    <span className={`ac-avatar ${special}`} style={special ? { width: size, height: size } : { width: size, height: size, ['--h' as string]: hue(name) }} aria-hidden="true">
      {letters}
    </span>
  );
}

const time = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
function day(ms: number) {
  const d = new Date(ms);
  const today = new Date();
  const yesterday = new Date(Date.now() - 86_400_000);
  if (d.toDateString() === today.toDateString()) return 'Today';
  if (d.toDateString() === yesterday.toDateString()) return 'Yesterday';
  return d.toLocaleDateString([], { weekday: 'long', day: 'numeric', month: 'long' });
}

function Bubble({ text, mine }: { text: string; mine: boolean }) {
  const [open, setOpen] = useState(false);
  const long = text.length > 420 || text.split('\n').length > 7;
  return (
    <div className={`ac-bubble${mine ? ' mine' : ''}${long && !open ? ' clamped' : ''}`}>
      <div className="ac-bubble-text">{text}</div>
      {long && <button type="button" className="ac-more" onClick={() => setOpen(o => !o)}>{open ? 'Show less' : 'Show more'}</button>}
    </div>
  );
}

function Row({ e, showRun, onAgent }: { e: ActivityEntry; showRun: boolean; onAgent?: (name: string) => void }) {
  const KindIcon = KIND_ICON[e.kind] ?? Info;
  const LevelIcon = LEVEL_ICON[e.level];
  const who = e.from ?? 'MAOF';
  const name = (n: string) => (onAgent && n !== 'MAOF' && n !== 'Team'
    ? <button type="button" className="ac-name" onClick={() => onAgent(n)} title={`Show only ${n}`}>{n}</button>
    : <span className="ac-name plain">{n}</span>);
  return (
    <li className={`ac-row lv-${e.level} kd-${e.kind}`}>
      <Avatar name={who} />
      <div className="ac-main">
        <div className="ac-head">
          {name(who)}
          {e.to && <><span className="ac-arrow" aria-label="to">→</span>{name(e.to)}</>}
          <span className="ac-kind"><KindIcon size={12} strokeWidth={2} />{KIND_LABEL[e.kind]}</span>
          {e.task && <span className="ac-chip" title="Step">{e.task}</span>}
          {showRun && e.run_name && <span className="ac-chip run" title="Run">{e.run_name}</span>}
          <time className="ac-time" dateTime={new Date(e.at_ms).toISOString()}>{time(e.at_ms)}</time>
        </div>
        <p className="ac-title">{LevelIcon && <LevelIcon size={15} strokeWidth={2} />}{e.title}</p>
        {e.body && <Bubble text={e.body} mine={who === 'You'} />}
        {e.details && (
          <details className="ac-details">
            <summary>Technical details</summary>
            <pre>{e.details}</pre>
          </details>
        )}
      </div>
    </li>
  );
}

type FeedProps = {
  entries: ActivityEntry[];
  /** Show which run each entry belongs to (off inside a run's own view). */
  showRun?: boolean;
  /** Keep the newest entry in view as entries arrive. */
  follow?: boolean;
  onAgent?: (name: string) => void;
  empty?: string;
  className?: string;
};

/** Entries oldest first, grouped by day, like a conversation. */
export function ActivityFeed({ entries, showRun = true, follow = true, onAgent, empty, className }: FeedProps) {
  const box = useRef<HTMLDivElement>(null);
  const atBottom = useRef(true);
  const last = entries[entries.length - 1]?.id;

  useLayoutEffect(() => {
    const el = box.current;
    if (el && follow && atBottom.current) el.scrollTop = el.scrollHeight;
  }, [last, follow]);
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const onScroll = () => { atBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80; };
    el.addEventListener('scroll', onScroll);
    return () => el.removeEventListener('scroll', onScroll);
  }, []);

  const groups: { day: string; rows: ActivityEntry[] }[] = [];
  for (const e of entries) {
    const d = day(e.at_ms);
    if (groups[groups.length - 1]?.day !== d) groups.push({ day: d, rows: [] });
    groups[groups.length - 1]!.rows.push(e);
  }
  return (
    <div ref={box} className={`ac-feed${className ? ` ${className}` : ''}`} aria-live="polite">
      {!entries.length && <p className="ac-empty">{empty ?? 'Nothing has happened yet.'}</p>}
      {groups.map(g => (
        <section key={g.day + g.rows[0]!.id}>
          <h3 className="ac-day"><span>{g.day}</span></h3>
          <ol className="ac-list">{g.rows.map(e => <Row key={e.id} e={e} showRun={showRun} onAgent={onAgent} />)}</ol>
        </section>
      ))}
    </div>
  );
}

/** Which levels each "Show" choice includes. */
export const DETAIL_LEVELS: Record<string, Level[]> = {
  important: ['info', 'success', 'warning', 'error'],
  problems: ['warning', 'error'],
  everything: ['debug', 'info', 'success', 'warning', 'error'],
};
