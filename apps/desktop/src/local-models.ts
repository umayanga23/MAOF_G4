// Local model library: File Explorer import, Models page and the built-in
// engine controls. Plain TypeScript rendering into the classic page host; all
// heavy work (header reads, copies, loading, generation) runs in Rust.
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';

type Media = 'ssd' | 'hdd' | 'unknown';
interface Volume { root: string; media: Media; removable: boolean; free_bytes: number; total_bytes: number }
interface GgufInfo { architecture: string; name: string | null; quantization: string; context_length: number | null; block_count: number | null; has_chat_template: boolean; split_count: number }
interface Preview { path: string; parts: string[]; size_bytes: number; info: GgufInfo; suggested_name: string; source: Volume; library: Volume; recommended: 'link' | 'copy'; reason: string; copy_possible: boolean; ram_estimate_bytes: number; ram_total_bytes: number; ram_available_bytes: number; ram_fit: 'fits' | 'tight' | 'too_large'; already_imported: string | null }
interface Loaded { bytes: number; locked: boolean; idle_seconds: number; in_use: boolean; load_ms: number }
export interface ModelRow { id: string; name: string; path: string; parts: string[]; size_bytes: number; storage: 'linked' | 'copied'; source_volume: Volume; info: GgufInfo; keep_in_ram: boolean; context_size: number; available: boolean; volume: Volume | null; ram_estimate_bytes: number; kv_bytes: number; loaded: Loaded | null }
interface Progress { copied_bytes: number; total_bytes: number; bytes_per_second: number }
interface ImportEvent { job_id: string; progress: Progress | null; model: ModelRow | null; error: string | null }
interface Generation { text: string; prompt_tokens: number; completion_tokens: number; load_ms: number; prompt_ms: number; generate_ms: number; tokens_per_second: number }
interface Resources { memory: { total_bytes: number; available_bytes: number }; physical_cores: number; logical_cores: number }

export interface Ui { modal(html: string): void; close(): void; toast(message: string, error?: boolean): void; render(): void; isPage(id: string): boolean; backToAgent(modelId?: string): Promise<void> }

const esc = (v: unknown) => String(v ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]!));
export const gb = (n: number) => n >= 1e9 ? `${(n / 1e9).toFixed(1)} GB` : `${Math.max(1, Math.round(n / 1e6))} MB`;
const drive = (v: Volume) => `${v.root} · ${v.media === 'ssd' ? 'SSD' : v.media === 'hdd' ? 'Hard disk' : 'Drive'}${v.removable ? ' · removable' : ''}`;

export let models: ModelRow[] = [];
let resources: Resources | undefined;
let preview: Preview | undefined;
let importJob: string | undefined;
const tests: Record<string, string> = {};
let ui: Ui;
/** True while the page was opened from Agents → Add agent; imports then return to that form. */
let fromAgent = false;
export function openModelsFromAgent(on: boolean) { fromAgent = on; }

export function initLocalModels(context: Ui) {
  ui = context;
  void listen<ImportEvent>('model-import', ({ payload: e }) => {
    if (e.job_id !== importJob) return;
    const bar = document.querySelector<HTMLElement>('#import-progress');
    if (e.progress && bar) {
      const p = e.progress, pct = p.total_bytes ? (100 * p.copied_bytes) / p.total_bytes : 0;
      bar.innerHTML = `<div class="meter"><i style="width:${pct.toFixed(1)}%"></i></div><small>${gb(p.copied_bytes)} of ${gb(p.total_bytes)} · ${gb(p.bytes_per_second)}/s${p.bytes_per_second ? ` · about ${Math.ceil((p.total_bytes - p.copied_bytes) / p.bytes_per_second)} s left` : ''}</small>`;
      return;
    }
    if (e.progress) return;
    importJob = undefined;
    if (e.error) { ui.toast(e.error, true); const b = document.querySelector<HTMLButtonElement>('#model-import-form [type="submit"]'); if (b) b.disabled = false; bar && (bar.innerHTML = ''); return; }
    ui.close();
    void refreshModels().then(async () => {
      if (fromAgent) { fromAgent = false; await ui.backToAgent(e.model!.id); ui.toast(`${e.model!.name} imported and selected for this agent.`); }
      else { ui.toast(`${e.model!.name} imported.`); if (ui.isPage('models')) ui.render(); }
    });
  });
}

export async function refreshModels(rerender = false) {
  try { [models, resources] = await Promise.all([invoke<ModelRow[]>('list_local_models'), invoke<Resources>('system_resources')]); }
  catch (e) { ui.toast(String(e), true); }
  if (rerender && ui.isPage('models')) ui.render();
}

export function modelsPage() {
  const r = resources;
  const loadedBytes = models.reduce((n, m) => n + (m.loaded?.bytes ?? 0), 0);
  const head = `<div class="page-heading"><div><div class="eyebrow">BUILT-IN ENGINE</div><h1>Local models</h1><p>Import GGUF models from any internal or external drive. Models run inside this app (llama.cpp, memory-mapped, ${r?.physical_cores ?? '?'} CPU cores), so agents need no Ollama or internet connection.</p></div><div class="button-row"><button data-model-back>← ${fromAgent ? 'Back to agent' : 'Agents'}</button><button data-model-refresh>Refresh</button><button class="primary" data-model-import>+ Import model</button></div></div>`;
  const metrics = r ? `<div class="metrics lm-metrics"><div class="metric"><span>RAM free</span><strong>${gb(r.memory.available_bytes)}<small> / ${gb(r.memory.total_bytes)}</small></strong><div class="meter"><i style="width:${(100 * (1 - r.memory.available_bytes / r.memory.total_bytes)).toFixed(0)}%"></i></div></div><div class="metric"><span>Models in RAM</span><strong>${models.filter(m => m.loaded).length}<small> · ${gb(loadedBytes)}</small></strong><div class="metric-foot">Shared by every agent using them</div></div><div class="metric"><span>Imported</span><strong>${models.length}</strong><div class="metric-foot">${models.filter(m => !m.available).length} unavailable</div></div><div class="metric"><span>CPU</span><strong>${r.physical_cores}<small> cores · ${r.logical_cores} threads</small></strong><div class="metric-foot">One local generation at a time, on all cores</div></div></div>` : '';
  const notice = `<div class="notice">Models load memory-mapped: Windows pages weights into RAM on demand and keeps them cached, and agents sharing a model share one copy. <strong>Keep in RAM</strong> locks a model so it is never paged out. Models on a hard disk or USB drive load faster after <strong>Copy to library</strong> (on your SSD). Using the disk as extra RAM (swap) would make generation far slower, so the engine unloads idle models instead.</div>`;
  if (!models.length) return head + metrics + notice + `<div class="empty"><h1>No local models yet</h1><p>Choose a .gguf file (for example a Q4_K_M build from Hugging Face). It can be on an internal disk or an external USB drive.</p><div class="button-row" style="justify-content:center;margin-top:18px"><button class="primary" data-model-import>+ Import model</button></div></div>`;
  return head + metrics + notice + `<div class="lm-list">${models.map(row).join('')}</div>`;
}

function row(m: ModelRow) {
  const fit = resources && m.ram_estimate_bytes > resources.memory.total_bytes * 0.9 ? '<span class="badge failed">Too large for this PC</span>' : '';
  const state = !m.available ? '<span class="badge failed">File missing</span>' : m.loaded ? `<span class="badge running">In RAM${m.loaded.locked ? ' · locked' : ''}</span>` : '<span class="badge">On disk</span>';
  return `<article class="panel lm-row" data-model="${esc(m.id)}"><div class="lm-main"><div class="lm-title"><h2>${esc(m.name)}</h2>${state}${fit}</div>
  <div class="lm-facts"><span>${esc(m.info.architecture)} · ${esc(m.info.quantization)}</span><span>${gb(m.size_bytes)} weights</span><span>~${gb(m.ram_estimate_bytes)} RAM at ${m.context_size} tokens</span><span>${m.storage === 'copied' ? 'Copied to library' : 'Linked in place'}</span><span>${m.volume ? esc(drive(m.volume)) : esc(drive(m.source_volume))}</span>${m.loaded ? `<span>Loaded in ${(m.loaded.load_ms / 1000).toFixed(1)} s</span>` : ''}</div>
  <small class="lm-path" title="${esc(m.path)}">${esc(m.path)}</small>
  ${!m.available ? `<p class="hint">${m.source_volume.removable ? `This model is on a removable drive (${esc(m.source_volume.root)}). Plug it in, then Refresh.` : 'The file was moved or deleted. Remove this entry and import it again.'}</p>` : ''}
  ${tests[m.id] ? `<pre class="lm-test">${esc(tests[m.id])}</pre>` : ''}</div>
  <form class="lm-settings" data-model-settings="${esc(m.id)}"><label>Context (tokens)<input name="context_size" type="number" min="512" max="${m.info.context_length ?? 262144}" step="256" value="${m.context_size}"></label><label class="lm-check"><input type="checkbox" name="keep_in_ram" ${m.keep_in_ram ? 'checked' : ''}> Keep in RAM</label><button type="submit">Save</button></form>
  <div class="lm-actions">${fromAgent && m.available ? `<button class="primary" data-model-use="${esc(m.id)}">Use for this agent</button>` : ''}${m.loaded ? `<button data-model-unload="${esc(m.id)}">Unload</button>` : `<button data-model-load="${esc(m.id)}" ${m.available ? '' : 'disabled'}>Load into RAM</button>`}<button data-model-test="${esc(m.id)}" ${m.available ? '' : 'disabled'}>Test</button><button class="danger" data-model-remove="${esc(m.id)}">Remove</button></div></article>`;
}

function previewHtml(p: Preview) {
  const fitText = { fits: `Fits in free RAM (~${gb(p.ram_estimate_bytes)} of ${gb(p.ram_available_bytes)} free).`, tight: `Needs ~${gb(p.ram_estimate_bytes)}; only ${gb(p.ram_available_bytes)} is free now. Close other programs before running it.`, too_large: `Needs ~${gb(p.ram_estimate_bytes)} but this PC has ${gb(p.ram_total_bytes)} RAM. Choose a smaller or more compressed (Q4) version.` }[p.ram_fit];
  return `<h2>Import local model</h2><form id="model-import-form">
  ${p.already_imported ? `<div class="notice">This file is already in the library as “${esc(p.already_imported)}”.</div>` : ''}
  <div class="lm-preview"><div><span>File</span><strong title="${esc(p.path)}">${esc(p.path)}</strong></div><div><span>Model</span><strong>${esc(p.info.architecture)} · ${esc(p.info.quantization)}${p.info.split_count > 1 ? ` · ${p.info.split_count} parts` : ''}</strong></div><div><span>Size</span><strong>${gb(p.size_bytes)}</strong></div><div><span>Trained context</span><strong>${p.info.context_length ?? 'unknown'} tokens</strong></div><div><span>Source drive</span><strong>${esc(drive(p.source))}</strong></div><div><span>Library drive</span><strong>${esc(drive(p.library))} · ${gb(p.library.free_bytes)} free</strong></div></div>
  <div class="notice ${p.ram_fit === 'too_large' ? 'error' : ''}">${fitText}${p.info.has_chat_template ? '' : ' This file has no chat template; a plain prompt format will be used.'}</div>
  <label>Name<input name="name" required maxlength="80" value="${esc(p.suggested_name)}"></label>
  <fieldset class="lm-modes"><legend>How to import</legend>
   <label class="lm-mode"><input type="radio" name="mode" value="link" ${p.recommended === 'link' ? 'checked' : ''}><span><strong>Link in place</strong>${p.recommended === 'link' ? ' (recommended)' : ''}<small>Instant. Uses the file where it is, with no copy.</small></span></label>
   <label class="lm-mode"><input type="radio" name="mode" value="copy" ${p.recommended === 'copy' ? 'checked' : ''} ${p.copy_possible ? '' : 'disabled'}><span><strong>Copy to library</strong>${p.recommended === 'copy' ? ' (recommended)' : ''}<small>${p.copy_possible ? `Copies ${gb(p.size_bytes)} to ${esc(p.library.root)} once, then loads from there. Safe to unplug the source afterwards.` : 'Unavailable: same drive, or not enough free space.'}</small></span></label>
  </fieldset><p class="hint">${esc(p.reason)}</p><div id="import-progress"></div>
  <div class="dialog-actions"><button type="button" data-model-cancel-import>Cancel</button><button type="submit" class="primary" ${p.ram_fit === 'too_large' ? 'disabled' : ''}>Import</button></div></form>`;
}

/** Handles clicks on data-model-* buttons. Returns true when the click was ours. */
export async function modelsClick(d: DOMStringMap): Promise<boolean> {
  if ('modelImport' in d) {
    const path = await open({ multiple: false, directory: false, title: 'Choose a GGUF model', filters: [{ name: 'GGUF model', extensions: ['gguf'] }] });
    if (typeof path !== 'string') return true;
    try { preview = await invoke<Preview>('inspect_local_model', { path }); ui.modal(previewHtml(preview)); }
    catch (e) { ui.toast(String(e), true); }
    return true;
  }
  if ('modelCancelImport' in d) { if (importJob) await invoke('cancel_model_import', { jobId: importJob }); else ui.close(); return true; }
  if ('modelBack' in d) { const was = fromAgent; fromAgent = false; await ui.backToAgent(); if (!was) ui.render(); return true; }
  if (d.modelUse) { fromAgent = false; await ui.backToAgent(d.modelUse); return true; }
  if ('modelRefresh' in d) { await refreshModels(true); return true; }
  const act = async (label: string, f: () => Promise<unknown>) => { try { await f(); } catch (e) { ui.toast(`${label}: ${e}`, true); } await refreshModels(true); };
  if (d.modelLoad) { ui.toast('Loading into RAM…'); await act('Load failed', async () => ui.toast(`Loaded in ${((await invoke<number>('load_local_model', { id: d.modelLoad })) / 1000).toFixed(1)} s.`)); return true; }
  if (d.modelUnload) { await act('Unload failed', () => invoke('unload_local_model', { id: d.modelUnload })); return true; }
  if (d.modelRemove) {
    const m = models.find(x => x.id === d.modelRemove);
    if (m && confirm(m.storage === 'copied' ? `Remove ${m.name} and delete its copy in the library?` : `Remove ${m.name} from the library? The original file is not deleted.`)) await act('Remove failed', () => invoke('remove_local_model', { id: d.modelRemove }));
    return true;
  }
  if (d.modelTest) {
    const id = d.modelTest; tests[id] = 'Running a short test on the CPU…'; ui.render();
    try { const g = await invoke<Generation>('test_local_model', { id }); tests[id] = `${g.text}\n\n${g.completion_tokens} tokens · ${g.tokens_per_second.toFixed(1)} tokens/s · prompt ${g.prompt_tokens} tokens in ${g.prompt_ms} ms${g.load_ms ? ` · load ${(g.load_ms / 1000).toFixed(1)} s` : ''}`; }
    catch (e) { tests[id] = `Test failed: ${e}`; }
    await refreshModels(true); return true;
  }
  return false;
}

/** Handles our forms. Returns true when the submit was ours. */
export async function modelsSubmit(form: HTMLFormElement): Promise<boolean> {
  const f = new FormData(form);
  if (form.id === 'model-import-form' && preview) {
    if (importJob) return true;
    form.querySelector<HTMLButtonElement>('[type="submit"]')!.disabled = true;
    const mode = String(f.get('mode') ?? preview.recommended);
    if (mode === 'link') form.querySelector('#import-progress')!.innerHTML = '<small>Adding…</small>';
    try { importJob = await invoke<string>('import_local_model', { path: preview.path, mode, name: String(f.get('name')).trim() }); }
    catch (e) { ui.toast(String(e), true); form.querySelector<HTMLButtonElement>('[type="submit"]')!.disabled = false; }
    return true;
  }
  if (form.dataset.modelSettings) {
    try { await invoke('update_local_model', { id: form.dataset.modelSettings, keepInRam: f.has('keep_in_ram'), contextSize: Number(f.get('context_size')) }); ui.toast('Saved. A loaded model picks up a RAM-lock change on its next load.'); }
    catch (e) { ui.toast(String(e), true); }
    await refreshModels(true);
    return true;
  }
  return false;
}

/** Agent-form <option>s for library models. */
export function builtinOptions(selected?: string | null) {
  return models.map(m => `<option value="builtin:${esc(m.id)}" ${selected === m.id ? 'selected' : ''} ${m.available ? '' : 'disabled'}>Built-in local model — ${esc(m.name)}${m.available ? '' : ' (file missing)'}</option>`).join('');
}
/** Per-agent memory for the scheduler: its own KV cache + scratch (weights are shared). */
export function agentMemoryMb(id: string) {
  const m = models.find(x => x.id === id);
  return m ? Math.max(64, Math.ceil((m.kv_bytes + 300 * 1024 * 1024) / (1024 * 1024))) : 256;
}
export function modelName(id: string) { return models.find(m => m.id === id)?.name ?? 'Missing local model'; }
