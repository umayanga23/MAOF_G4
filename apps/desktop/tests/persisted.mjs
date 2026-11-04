// Reads what the app committed to its SQLite workspace (workspace.db) for persistence checks.
import {DatabaseSync} from 'node:sqlite';
import {existsSync,readFileSync} from 'node:fs';
import {resolve} from 'node:path';

export function persistedWorkspace(directory){
 const db=new DatabaseSync(resolve(directory,'workspace.db'),{readOnly:true});
 try{const rows=table=>db.prepare(`SELECT data FROM ${table} ORDER BY position`).all().map(r=>JSON.parse(r.data));
  return {agents:rows('agents'),workflows:rows('workflows'),runs:rows('runs'),documents:rows('documents')};}
 finally{db.close();}
}
/** Every byte the store wrote (database plus write-ahead log), for "never persisted" checks. */
export function persistedBytes(directory){
 return ['workspace.db','workspace.db-wal'].map(f=>resolve(directory,f)).filter(existsSync).map(f=>readFileSync(f,'latin1')).join('');
}
