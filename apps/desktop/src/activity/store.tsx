import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { invoke, isTauri } from '@tauri-apps/api/core';

export type Level = 'debug' | 'info' | 'success' | 'warning' | 'error';
export type Kind = 'message' | 'thinking' | 'tool' | 'decision' | 'question' | 'waiting' | 'run' | 'system';

/** One activity log entry, written by the engine in plain words. */
export interface ActivityEntry {
  id: number;
  at_ms: number;
  level: Level;
  kind: Kind;
  run_id?: string;
  run_name?: string;
  task?: string;
  /** Who acts or speaks: an agent, "You" or "MAOF". */
  from?: string;
  /** Who it is addressed to, for messages. */
  to?: string;
  title: string;
  body?: string;
  details?: string;
}
interface Page { entries: ActivityEntry[]; last_id: number; folder: string }

interface ActivityValue {
  entries: ActivityEntry[];
  /** Folder holding the daily log files. */
  folder: string;
  /** Empties the live view (the log files are kept). */
  clear: () => void;
}

const KEEP = 5000;
const POLL_MS = 1000;
const Context = createContext<ActivityValue>({ entries: [], folder: '', clear: () => {} });

/** Polls the engine for new activity entries once a second, for every page. */
export function ActivityProvider({ children }: { children: ReactNode }) {
  const [entries, setEntries] = useState<ActivityEntry[]>([]);
  const [folder, setFolder] = useState('');
  const after = useRef(0);

  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    const pull = async () => {
      try {
        const page = await invoke<Page>('activity_log', { after: after.current, limit: KEEP });
        if (!alive) return;
        setFolder(page.folder);
        if (page.last_id < after.current) after.current = 0; // the app restarted with a fresh log
        if (page.entries.length) {
          after.current = page.entries[page.entries.length - 1]!.id;
          setEntries(old => {
            const merged = old.concat(page.entries);
            return merged.length > KEEP ? merged.slice(merged.length - KEEP) : merged;
          });
        }
      } catch { /* the next poll retries */ }
    };
    void pull();
    const id = window.setInterval(() => void pull(), POLL_MS);
    return () => { alive = false; window.clearInterval(id); };
  }, []);

  const clear = useCallback(() => {
    setEntries([]);
    void invoke('clear_activity_view').catch(() => {});
  }, []);

  return <Context.Provider value={{ entries, folder, clear }}>{children}</Context.Provider>;
}

export function useActivity() {
  return useContext(Context);
}
