import {test,expect} from '@playwright/test';
import {spawn} from 'node:child_process';
import {createInterface} from 'node:readline';
import {createServer} from 'node:http';
import {resolve} from 'node:path';
import {persistedBytes} from './persisted.mjs';

// A fake OpenAI-compatible service on this PC stands in for a cloud provider: no real key, no cost.
test('cloud model provider: add with key, test connection, run an agent on it, key never persisted',async({page})=>{
 const KEY='sk-fake-provider-key-123456';const calls:{url:string;auth?:string;body?:any}[]=[];
 const fake=createServer(async(req,res)=>{
  let input='';for await(const chunk of req)input+=chunk;
  calls.push({url:req.url!,auth:req.headers.authorization,body:input?JSON.parse(input):undefined});
  res.setHeader('Content-Type','application/json');
  if(req.headers.authorization!==`Bearer ${KEY}`){res.statusCode=401;res.end(JSON.stringify({error:{message:'bad key'}}));return;}
  if(req.method==='GET'&&req.url==='/v1/models'){res.end(JSON.stringify({data:[{id:'fake-model'},{id:'fake-mini'}]}));return;}
  if(req.method==='POST'&&req.url==='/v1/chat/completions'){res.end(JSON.stringify({choices:[{message:{content:'CLOUD_PROVIDER_RESULT'}}],usage:{prompt_tokens:40,completion_tokens:7}}));return;}
  res.statusCode=404;res.end('{}');
 });
 await new Promise<void>(r=>fake.listen(0,'127.0.0.1',r));
 const baseUrl=`http://127.0.0.1:${(fake.address() as any).port}/v1`;
 const directory=resolve('../..','.cache',`providers-ui-${Date.now()}`);
 const child=spawn(resolve('../..','target/debug/examples/ui_bridge.exe'),[directory],{windowsHide:true});
 let seq=0;const pending=new Map<number,{resolve:(value:any)=>void,reject:(error:Error)=>void}>();
 createInterface({input:child.stdout}).on('line',line=>{const r=JSON.parse(line),p=pending.get(r.id);pending.delete(r.id);r.error?p?.reject(new Error(r.error)):p?.resolve(r.value);});
 const rpc=(cmd:string,args:any={})=>new Promise<any>((resolve,reject)=>{const id=++seq;pending.set(id,{resolve,reject});child.stdin.write(JSON.stringify({id,cmd,args})+'\n');});
 try{
  await page.exposeFunction('rustInvoke',rpc);
  await page.addInitScript(()=>{const w=window as any;w.isTauri=true;w.__TAURI_INTERNALS__={invoke:(cmd:string,args:any)=>w.rustInvoke(cmd,args)};});
  await page.goto('/');await page.getByRole('button',{name:'Continue offline'}).click();
  await page.locator('nav [data-nav="settings"]').click();
  await expect(page.getByRole('heading',{name:'Model providers'})).toBeVisible();

  // Add the provider with its key.
  await page.getByLabel('Service').selectOption({label:'Other OpenAI-compatible'});
  await page.getByLabel('Name',{exact:true}).fill('Fake cloud');
  await page.getByLabel('Base URL').fill(baseUrl);
  await page.getByLabel('API key').fill(KEY);
  await page.getByRole('button',{name:'Add provider'}).click();
  const row=page.locator('[data-provider="fake-cloud"]');
  await expect(row.getByText('Key saved')).toBeVisible();
  await row.getByRole('button',{name:'Test connection'}).click();
  await expect(row.getByText('Connected · 2 models: fake-mini, fake-model')).toBeVisible();

  // Switch the Researcher agent to the cloud model.
  await page.locator('nav [data-nav="agents"]').click();
  await page.locator('[data-edit-agent="researcher"]').click();
  await page.getByLabel('Agent connection').selectOption({label:'Cloud model — Fake cloud'});
  await page.getByLabel('Model name').fill('fake-model');
  await page.getByRole('button',{name:'Save agent',exact:true}).click();
  await expect(page.getByRole('dialog')).not.toBeVisible();
  const agent=(await rpc('snapshot')).workspace.agents.find((a:any)=>a.id==='researcher');
  expect(agent.provider_id).toBe('fake-cloud');expect(agent.external).toBeNull();

  // Run a one-step workflow in Live mode: the step goes to the fake provider.
  const settings=(await rpc('snapshot')).workspace.settings;
  await rpc('command',{command:{type:'save_settings',settings:{...settings,mode:'ollama'}}});
  await rpc('command',{command:{type:'save_workflow',workflow:{id:'cloud-run',name:'Cloud check',tasks:[{id:'ask',name:'Ask the cloud model',agent_id:'researcher',assignment:'manual',required_capabilities:[],dependencies:[],steps:1,publish_report:false,fail_once:false,document_id:null,release_after_ms:0,resource_plan:[]}]}}});
  await rpc('command',{command:{type:'launch',workflow_id:'cloud-run',prompt:'Summarise multi-agent scheduling.'}});
  await expect.poll(async()=>(await rpc('snapshot')).workspace.runs.at(-1).status,{timeout:20000}).toBe('completed');
  const task=(await rpc('snapshot')).workspace.runs.at(-1).tasks[0];
  expect(task.output).toContain('CLOUD_PROVIDER_RESULT');
  expect(task.tokens).toBe(47);
  const chat=calls.find(c=>c.url==='/v1/chat/completions')!;
  expect(chat.body.model).toBe('fake-model');
  expect(chat.body.messages[1].content).toContain('Summarise multi-agent scheduling.');

  // The key went to the provider only: never to the workspace database or its log.
  expect(persistedBytes(directory)).not.toContain(KEY);
  expect(JSON.stringify(await rpc('snapshot'))).not.toContain(KEY);
 }finally{child.kill();fake.close();}
});
