import { useCallback, useEffect, useState, type FormEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { CheckCircle2, KeyRound, PlugZap, Trash2 } from 'lucide-react';
import { useWorkspace } from '../app/workspace';
import type { ModelProvider, ProviderKind } from '../types';
import './providers.css';

const PRESETS: { label: string; kind: ProviderKind; base_url: string }[] = [
  { label: 'OpenAI', kind: 'open_ai_compatible', base_url: 'https://api.openai.com/v1' },
  { label: 'Groq', kind: 'open_ai_compatible', base_url: 'https://api.groq.com/openai/v1' },
  { label: 'OpenRouter', kind: 'open_ai_compatible', base_url: 'https://openrouter.ai/api/v1' },
  { label: 'Anthropic', kind: 'anthropic', base_url: 'https://api.anthropic.com' },
  { label: 'Google Gemini', kind: 'gemini', base_url: 'https://generativelanguage.googleapis.com' },
  { label: 'Other OpenAI-compatible', kind: 'open_ai_compatible', base_url: '' },
];
const KIND_LABEL: Record<ProviderKind, string> = { open_ai_compatible: 'OpenAI-compatible', anthropic: 'Anthropic', gemini: 'Google Gemini' };
type Status = { id: string; has_key: boolean };
type Test = { ok: boolean; text: string };

function slug(name: string, taken: string[]) {
  const base = name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '').slice(0, 32) || 'provider';
  let id = base;
  for (let n = 2; taken.includes(id); n++) id = `${base}-${n}`;
  return id;
}

/** Settings → Model providers. Keys go straight to Windows Credential Manager through the Rust side. */
export function ProvidersPanel() {
  const { connected, snapshot, send, busy, toast } = useWorkspace();
  const [keys, setKeys] = useState<Status[]>([]);
  const [tests, setTests] = useState<Record<string, Test>>({});
  const [preset, setPreset] = useState(0);
  const [name, setName] = useState(PRESETS[0]!.label);
  const [baseUrl, setBaseUrl] = useState(PRESETS[0]!.base_url);
  const [key, setKey] = useState('');
  const [replacing, setReplacing] = useState<string>();
  const settings = snapshot?.workspace.settings;
  const providers = settings?.providers ?? [];
  const agents = snapshot?.workspace.agents ?? [];

  const loadKeys = useCallback(async () => {
    if (!connected) return;
    try { setKeys(await invoke<Status[]>('provider_keys')); } catch (e) { toast(String(e), true); }
  }, [connected, toast]);
  const providerIds = providers.map(p => p.id).join(',');
  useEffect(() => { void loadKeys(); }, [loadKeys, providerIds]);

  const choose = (index: number) => {
    const p = PRESETS[index]!;
    setPreset(index);
    setName(p.label);
    setBaseUrl(p.base_url);
  };

  const add = async (e: FormEvent) => {
    e.preventDefault();
    if (!settings) return;
    const provider: ModelProvider = { id: slug(name, providers.map(p => p.id)), name: name.trim(), kind: PRESETS[preset]!.kind, base_url: baseUrl.trim().replace(/\/+$/, '') };
    if (!(await send({ type: 'save_settings', settings: { ...settings, providers: [...providers, provider] } }))) return;
    try {
      await invoke('set_provider_key', { providerId: provider.id, key });
      toast(`${provider.name} added. Its key is saved in Windows Credential Manager.`);
      setKey('');
      choose(0);
    } catch (err) {
      toast(`${provider.name} was added, but the key was not saved: ${err}`, true);
    }
    await loadKeys();
  };

  const saveKey = async (provider: ModelProvider, value: string) => {
    try {
      await invoke('set_provider_key', { providerId: provider.id, key: value });
      setReplacing(undefined);
      setTests(t => ({ ...t, [provider.id]: { ok: true, text: 'Key saved. Test the connection to check it.' } }));
    } catch (err) { toast(String(err), true); }
    await loadKeys();
  };

  const test = async (provider: ModelProvider) => {
    setTests(t => ({ ...t, [provider.id]: { ok: true, text: 'Testing…' } }));
    try {
      const models = await invoke<string[]>('test_provider', { providerId: provider.id });
      const sample = models.slice(0, 4).join(', ');
      setTests(t => ({ ...t, [provider.id]: { ok: true, text: `Connected · ${models.length} models${sample ? `: ${sample}${models.length > 4 ? '…' : ''}` : ''}` } }));
    } catch (err) {
      setTests(t => ({ ...t, [provider.id]: { ok: false, text: String(err) } }));
    }
  };

  const remove = async (provider: ModelProvider) => {
    if (!settings || !window.confirm(`Remove ${provider.name} and delete its saved API key?`)) return;
    if (!(await send({ type: 'save_settings', settings: { ...settings, providers: providers.filter(p => p.id !== provider.id) } }))) return;
    try { await invoke('delete_provider_key', { providerId: provider.id }); } catch (err) { toast(String(err), true); }
  };

  return (
    <section className="pv-panel" aria-labelledby="pv-title">
      <div className="pv-head">
        <div>
          <h2 id="pv-title">Model providers</h2>
          <p className="pv-hint">Let agents use a cloud AI model with your own API key. Keys are stored in Windows Credential Manager on this PC, never in the workspace, logs or exports. In Live mode, choose the provider in each agent’s settings.</p>
        </div>
      </div>
      {!connected && <p className="pv-hint">Open the desktop app to manage providers.</p>}
      {providers.length > 0 && (
        <ul className="pv-list">
          {providers.map(p => {
            const hasKey = keys.find(k => k.id === p.id)?.has_key;
            const users = agents.filter(a => a.provider_id === p.id).map(a => a.name);
            const result = tests[p.id];
            return (
              <li key={p.id} className="pv-row" data-provider={p.id}>
                <div className="pv-row-main">
                  <div className="pv-name"><strong>{p.name}</strong><span className="pv-kind">{KIND_LABEL[p.kind]}</span>
                    <span className={`pv-key ${hasKey ? 'ok' : 'missing'}`}>{hasKey ? 'Key saved' : 'No key'}</span></div>
                  <span className="pv-url">{p.base_url}</span>
                  {users.length > 0 && <span className="pv-url">Used by: {users.join(', ')}</span>}
                  {result && <span className={`pv-result ${result.ok ? 'ok' : 'error'}`} role="status">{result.ok && result.text.startsWith('Connected') && <CheckCircle2 size={14} />}{result.text}</span>}
                  {replacing === p.id && <KeyForm label={`New API key for ${p.name}`} onSave={value => void saveKey(p, value)} onCancel={() => setReplacing(undefined)} />}
                </div>
                <div className="pv-actions">
                  <button type="button" className="pv-btn" onClick={() => void test(p)} disabled={!hasKey}><PlugZap size={16} />Test connection</button>
                  <button type="button" className="pv-btn" onClick={() => setReplacing(p.id)}><KeyRound size={16} />{hasKey ? 'Replace key' : 'Add key'}</button>
                  <button type="button" className="pv-btn danger" onClick={() => void remove(p)} disabled={users.length > 0 || busy}
                    title={users.length ? `Change these agents first: ${users.join(', ')}` : undefined} aria-label={`Remove ${p.name}`}><Trash2 size={16} /></button>
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {connected && providers.length < 8 && (
        <form className="pv-add" onSubmit={e => void add(e)}>
          <h3>Add a provider</h3>
          <div className="pv-grid">
            <label>Service<select value={preset} onChange={e => choose(Number(e.target.value))}>{PRESETS.map((p, i) => <option key={p.label} value={i}>{p.label}</option>)}</select></label>
            <label>Name<input required maxLength={60} value={name} onChange={e => setName(e.target.value)} /></label>
            <label>Base URL<input required type="url" value={baseUrl} onChange={e => setBaseUrl(e.target.value)} placeholder="https://…/v1" /></label>
            <label>API key<input required type="password" autoComplete="off" value={key} onChange={e => setKey(e.target.value)} placeholder="Paste the key from the provider’s website" /></label>
          </div>
          <div className="pv-add-foot">
            <p className="pv-hint">Using a provider sends each step’s prompt and context to that service and may cost money per token.</p>
            <button type="submit" className="pv-btn primary" disabled={busy}>Add provider</button>
          </div>
        </form>
      )}
    </section>
  );
}

function KeyForm({ label, onSave, onCancel }: { label: string; onSave: (key: string) => void; onCancel: () => void }) {
  const [value, setValue] = useState('');
  return (
    <form className="pv-keyform" onSubmit={e => { e.preventDefault(); onSave(value); }}>
      <input type="password" autoComplete="off" required aria-label={label} placeholder={label} value={value} onChange={e => setValue(e.target.value)} />
      <button type="submit" className="pv-btn primary">Save key</button>
      <button type="button" className="pv-btn" onClick={onCancel}>Cancel</button>
    </form>
  );
}
