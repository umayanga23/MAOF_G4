import { defineConfig } from '@playwright/test';
export default defineConfig({
  testDir:'./tests',timeout:60000,workers:1,
  // The engine may hold a step until host RAM frees up (memory admission), so UI checks wait longer than 5 s.
  expect:{timeout:20000},
  use:{channel:'msedge',viewport:{width:1440,height:1050},baseURL:'http://127.0.0.1:1420',screenshot:'only-on-failure'},
  webServer:{command:'npm run dev',url:'http://127.0.0.1:1420',reuseExistingServer:false,timeout:60000},
});
