// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { createElement } from 'react';
import { readShellHtml } from '../helpers/read-frontend-js.js';
import { renderToHtml } from '../../frontend/src/island.ts';
import { SettingsDialog } from '../../frontend/src/app-shell/ui/settings/dialog.tsx';
import { listFrontendSourceFiles, readHostApiSource } from '../helpers/read-frontend-js.js';

vi.mock('../../frontend/src/host/api.ts', () => ({
  fetchConfig: vi.fn(),
  setConfig: vi.fn(),
  invoke: vi.fn(),
}));

import * as api from '../../frontend/src/host/api.ts';

const root = join(dirname(fileURLToPath(import.meta.url)), '../..');
const appShellSrc = listFrontendSourceFiles(join(root, 'frontend/src/app-shell'))
  .sort()
  .map((abs) => readFileSync(abs, 'utf8'))
  .join('\n');
const indexHtml = [readShellHtml(), appShellSrc].join('\n');
const settingsDialogSrc = appShellSrc;
const apiSrc = readHostApiSource();

const MCP_PORT = 19876;
const HEALTH_MCP = `http://127.0.0.1:${MCP_PORT}/mcp/<scene_slot>`;
const CURSOR_URL = HEALTH_MCP.replace('<scene_slot>', 'cursor');
const LIVE_HANDLE = 'ticket-live-reuse';
const ROTATED_HANDLE = 'ticket-after-rotate';
const CURSOR_ENV = 'LULU_SPARK_CURSOR_MCP_AB12';
const CURSOR_ENV_ROTATED = 'LULU_SPARK_CURSOR_MCP_CD34';
const CODEX_ENV = 'LULU_SPARK_CODEX_MCP_AB12';
const CLAUDE_ENV = 'LULU_SPARK_CLAUDE_MCP_AB12';

function ideEnvVar(channel, rotated = false) {
  const bases = {
    cursor: 'LULU_SPARK_CURSOR_MCP',
    codex: 'LULU_SPARK_CODEX_MCP',
    claude: 'LULU_SPARK_CLAUDE_MCP',
  };
  return `${bases[channel] || bases.cursor}_${rotated ? 'CD34' : 'AB12'}`;
}
const TOOLS_SNAPSHOT = {
  channels: ['spark', 'cursor', 'codex', 'claude', 'mobile'],
  groups: [
    {
      id: 'notes',
      label: 'Notes',
      tools: [
        { name: 'create_note', description: 'Create a note' },
        { name: 'list_notes_categories', description: 'Categories' },
      ],
    },
    {
      id: 'todo',
      label: 'Todo',
      tools: [{ name: 'list_todo_tasks', description: 'List todos' }],
    },
  ],
  enabled: {
    spark: ['create_note', 'list_notes_categories', 'list_todo_tasks'],
    cursor: ['create_note', 'list_notes_categories', 'list_todo_tasks'],
    codex: ['create_note', 'list_notes_categories', 'list_todo_tasks'],
    claude: ['create_note', 'list_notes_categories', 'list_todo_tasks'],
    mobile: ['list_notes_categories', 'list_todo_tasks'],
  },
};

const FIVE_GROUP_SNAPSHOT = {
  channels: ['spark', 'cursor', 'codex', 'claude', 'mobile'],
  spark_only_tools: ['delete_doc'],
  unavailable_by_channel: {
    spark: [],
    cursor: ['get_read_later'],
    codex: ['get_read_later'],
    claude: ['get_read_later'],
    mobile: ['get_read_later'],
  },
  groups: [
    { id: 'global', label: 'Global', tools: [{ name: 'search' }] },
    {
      id: 'workspace',
      label: 'Workspace',
      tools: [{ name: 'list_workspaces' }, { name: 'create_workspace' }],
    },
    { id: 'project', label: 'Project', tools: [{ name: 'list_projects' }] },
    {
      id: 'document',
      label: 'Document',
      tools: [{ name: 'get_doc_file' }, { name: 'create_doc' }, { name: 'delete_doc' }],
    },
    { id: 'read_later', label: 'Read Later', tools: [{ name: 'get_read_later' }] },
  ],
  enabled: {},
};

function mountSettingsDom() {
  document.body.innerHTML = renderToHtml(createElement(SettingsDialog));
}

function baseConfig(overrides = {}) {
  return {
    spark_root: '',
    assistant_engine: 'host',
    mcp_port: MCP_PORT,
    llm: {
      host: {
        platform: 'glm',
        base_url: 'https://open.bigmodel.cn/api/paas/v4',
        model: '',
        key_saved: false,
      },
    },
    ...overrides,
  };
}

function parseServerBlock(text) {
  const json = JSON.parse(text);
  if (json && typeof json === 'object' && json.url) return json;
  if (json?.mcpServers && typeof json.mcpServers === 'object') {
    const first = Object.values(json.mcpServers)[0];
    if (first && first.url) return first;
  }
  const nested = Object.values(json).find(
    (value) => value && typeof value === 'object' && value.url,
  );
  if (nested) return nested;
  throw new Error(`mcp.json server block not found in: ${text}`);
}

function expectNoAuthHeaders(text) {
  expect(text).not.toMatch(/headers/i);
  expect(text).not.toMatch(/Authorization/i);
  expect(text).not.toMatch(/bearer_token/i);
}

function serverBlockText() {
  const el = document.getElementById('settings-mcp-server-block');
  if (!el) throw new Error('settings-mcp-server-block missing');
  return el.value ?? el.textContent ?? '';
}

function resultText() {
  return document.getElementById('settings-result-mcp')?.textContent ?? '';
}

function logSurfaces() {
  return [
    resultText(),
    document.getElementById('settings-mcp-log')?.textContent ?? '',
    ...consoleSpies.flatMap((spy) => spy.mock.calls.map((args) => args.map(String).join(' '))),
  ].join('\n');
}

function invokedNames() {
  return api.invoke.mock.calls.map(([cmd]) => cmd);
}

async function openMcpPanel() {
  const { openSettingsDialog } = await import(
    '../../frontend/src/app-shell/commands/settings/dialog.ts'
  );
  await openSettingsDialog({ panel: 'mcp' });
  api.invoke.mockClear();
}

async function clickId(id) {
  const el = document.getElementById(id);
  if (!el) throw new Error(`${id} missing`);
  el.click();
  await vi.waitFor(() => expect(api.invoke).toHaveBeenCalled());
  await vi.waitFor(() => expect(resultText().length).toBeGreaterThan(0));
}

const consoleSpies = [];
let writeText;

describe('Settings MCP panel markup', () => {
  it('adds an independent MCP nav item and panel beside Notes / Agent', () => {
    const nav = indexHtml.match(/<nav id="settings-nav">([\s\S]*?)<\/nav>/)?.[1] ?? '';
    expect(nav).not.toMatch(/data-panel="spark"/);
    expect(nav).toMatch(/data-panel="notes"/);
    expect(nav).not.toMatch(/data-panel="knowledge"/);
    expect(nav).toMatch(/data-panel="llm"/);
    expect(nav).not.toMatch(/data-panel="github"/);
    expect(nav).toMatch(/data-panel="mcp"[^>]*>\s*MCP/);
    expect(indexHtml).toMatch(/id="settings-panels"/);
    const appCss = readFileSync(join(root, 'frontend/app.css'), 'utf8');
    expect(appCss).toMatch(
      /#settings-panels\s*\{[^}]*overflow:\s*hidden/,
    );
    expect(appCss).not.toMatch(
      /#settings-panels\s*\{[^}]*padding:\s*16px 20px/,
    );
    expect(appCss).toMatch(
      /\.settings-panel\.active\s*\{[^}]*overflow-x:\s*hidden/,
    );
    expect(appCss).toMatch(
      /\.settings-panel\.active\s*\{[^}]*overflow-y:\s*auto/,
    );
    expect(appCss).not.toMatch(
      /\.settings-tabs\s*\{[^}]*margin:\s*-16px/,
    );
    expect(appCss).toMatch(
      /#settings-mcp-tickets-ide:not\(\[hidden\]\)\s*\{[^}]*display:\s*flex/,
    );
    expect(appCss).not.toMatch(
      /#settings-mcp-tickets-ide\s*\{[^}]*display:\s*flex/,
    );
    expect(indexHtml).toMatch(/id="settings-panel-mcp"/);
    expect(indexHtml).not.toMatch(/id="settings-panel-spark"/);
    expect(indexHtml).toMatch(/id="settings-panel-notes"/);
    expect(indexHtml).not.toMatch(/id="settings-panel-knowledge"/);
    expect(indexHtml).toMatch(/id="settings-panel-llm"/);
    expect(indexHtml).not.toMatch(/id="settings-panel-github"/);
    expect(indexHtml).toMatch(/value="cursor">Cursor</);
    expect(indexHtml).not.toMatch(/>Cursor IDE</);
    expect(indexHtml).toMatch(/value="codex">Codex</);
    expect(indexHtml).toMatch(/value="claude">Claude</);
    expect(indexHtml).toMatch(/value="zcode">ZCode</);
    expect(indexHtml).toMatch(/value="workbuddy">WorkBuddy</);
    expect(indexHtml).toMatch(/value="doubao">Doubao</);
    expect(indexHtml).toMatch(/value="zcode">\/mcp\/zcode</);
    expect(indexHtml).toMatch(/value="workbuddy">\/mcp\/workbuddy</);
    expect(indexHtml).toMatch(/value="doubao">\/mcp\/doubao</);
    expect(indexHtml).toMatch(/value="cursor">\/mcp\/cursor</);
    expect(indexHtml).not.toMatch(/\/mcp\/cursor_ide/);
  });

  it('keeps one state-dependent cursor ticket button plus Copy', () => {
    const mcpStart = indexHtml.search(/id="settings-panel-mcp"/);
    expect(mcpStart, 'settings-panel-mcp markup').toBeGreaterThan(-1);
    const fromMcp = indexHtml.slice(mcpStart);
    const footerAt = fromMcp.search(/id="settings-dialog-footer"/);
    const nextPanelAt = fromMcp.slice('id="settings-panel-mcp"'.length).search(/id="settings-panel-/);
    let end = fromMcp.length;
    if (footerAt >= 0) end = Math.min(end, footerAt);
    if (nextPanelAt >= 0) end = Math.min(end, nextPanelAt + 'id="settings-panel-mcp"'.length);
    const panel = fromMcp.slice(0, end);
    expect(panel).toMatch(/data-tab="tickets"/);
    expect(panel).toMatch(/data-tab="tools"/);
    expect(panel).toMatch(/id="settings-tab-mcp-tickets"/);
    expect(panel).toMatch(/id="settings-tab-mcp-tools"/);
    expect(indexHtml).toMatch(/id="settings-mcp-ticket-channel"/);
    expect(indexHtml).not.toMatch(/id="btn-settings-mcp-primary"/);
    expect(indexHtml).toMatch(/id="btn-settings-mcp-copy"/);
    expect(indexHtml).toMatch(/id="btn-settings-mcp-discard"/);
    expect(indexHtml).not.toMatch(/>Refresh</);
    expect(indexHtml).not.toMatch(/>Generate</);
    expect(indexHtml).not.toMatch(/MCP Spark settings/);
    expect(indexHtml).toMatch(/value="spark">Spark</);
    expect(indexHtml).toMatch(/id="settings-mcp-tickets-spark"/);
    expect(indexHtml).toMatch(/id="settings-mcp-server-block"/);
    expect(indexHtml).not.toMatch(/id="settings-mcp-server-block-label"/);
    expect(indexHtml).not.toMatch(/>Cursor server block</);
    expect(indexHtml).not.toMatch(/>Codex server block</);
    expect(indexHtml).not.toMatch(/>Claude server block</);
    expect(indexHtml).not.toMatch(/>ZCode server block</);
    expect(indexHtml).not.toMatch(/id="btn-settings-mcp-generate"/);
    expect(indexHtml).not.toMatch(/id="btn-settings-mcp-rotate"/);
    expect(indexHtml).not.toMatch(/id="btn-settings-mcp-spark-expire"/);
    expect(indexHtml).not.toMatch(/>Expire</);
    expect(indexHtml).toMatch(/id="settings-mcp-device-list"/);
    expect(indexHtml).not.toMatch(/id="settings-mcp-revoke-slot"/);
    expect(indexHtml).not.toMatch(/id="btn-settings-mcp-revoke"/);
    expect(indexHtml).toMatch(/id="settings-mcp-channel"/);
    expect(indexHtml).toMatch(/id="settings-mcp-tool-groups"/);
    expect(indexHtml).toMatch(/id="btn-settings-mcp-tools-select-all"/);
    expect(indexHtml).toMatch(/id="btn-settings-mcp-tools-deselect-all"/);
    expect(indexHtml).not.toMatch(/id="btn-settings-mcp-tools-save"/);
    expect(indexHtml).toMatch(/value="mobile"/);
    expect(panel).not.toMatch(/PKCE|authorization code|Cursor Connect|system notification/i);
  });

  it('exposes invoke on the frontend api module used by Settings', () => {
    expect(apiSrc).toMatch(/export async function invoke\b/);
  });

  it('includes this file in npm test', () => {
    const pkg = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
    expect(pkg.scripts.test).toMatch(/vitest run --dir tests/);
  });
});

describe('Settings MCP panel actions', () => {
  beforeEach(async () => {
    vi.resetModules();
    vi.clearAllMocks();
    consoleSpies.length = 0;
    for (const level of ['log', 'debug', 'info', 'warn', 'error']) {
      consoleSpies.push(vi.spyOn(console, level).mockImplementation(() => {}));
    }
    writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    });
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input) => {
        const url = String(input);
        if (url.includes('/health')) {
          return {
            ok: true,
            json: async () => ({ ok: true, mcp: HEALTH_MCP }),
          };
        }
        throw new Error(`unexpected fetch: ${url}`);
      }),
    );
    mountSettingsDom();
    api.fetchConfig.mockResolvedValue(baseConfig());
    api.setConfig.mockResolvedValue(baseConfig());
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_channel_tools') return structuredClone(TOOLS_SNAPSHOT);
      if (cmd === 'set_mcp_channel_tools') return { ok: true };
      if (cmd === 'get_mcp_ticket_view') {
        const channel = args?.channel || 'cursor';
        if (channel === 'spark') {
          return { channel: 'spark', state: 'live', hint: '••••ab12' };
        }
        if (channel === 'mobile') {
          return {
            channel: 'mobile',
            devices: [
              { device_id: 'phone-1', device_label: 'Pixel', revoked: false, hint: '••••c4e2' },
              { device_id: 'phone-2', device_label: 'Old', revoked: true, hint: '••••99aa' },
            ],
          };
        }
        return { channel: 'cursor', state: 'none' };
      }
      if (cmd === 'revoke_mcp_device_ticket' || cmd === 'revoke_mcp_slot_ticket') {
        return { ok: true };
      }
      const channel = args?.channel || 'cursor';
      const rotating = cmd === 'rotate_cursor_ide_ticket';
      return {
        handle: rotating ? ROTATED_HANDLE : LIVE_HANDLE,
        env_var: ideEnvVar(channel, rotating),
      };
    });
    await import('../../frontend/src/app-shell/commands/settings/dialog.ts');
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('paints the cursor URL block without issuing or rotating', async () => {
    await openMcpPanel();
    expect(document.getElementById('btn-settings-mcp-primary')).toBeNull();
    expect(document.getElementById('btn-settings-mcp-copy').disabled).toBe(false);
    expect(document.getElementById('btn-settings-mcp-discard').hidden).toBe(true);
    expect(parseServerBlock(serverBlockText()).url).toBe(CURSOR_URL);
    expectNoAuthHeaders(serverBlockText());
    expect(invokedNames()).not.toContain('issue_cursor_ide_ticket');
    expect(invokedNames()).not.toContain('rotate_cursor_ide_ticket');
  });

  it('live cursor view shows Discard and never rotates', async () => {
    const fallback = api.invoke.getMockImplementation();
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_ticket_view' && (args?.channel || 'cursor') === 'cursor') {
        return { channel: 'cursor', state: 'live', handle: LIVE_HANDLE, env_var: CURSOR_ENV };
      }
      return fallback(cmd, args);
    });
    await openMcpPanel();
    expect(document.getElementById('btn-settings-mcp-primary')).toBeNull();
    expect(document.getElementById('btn-settings-mcp-copy').disabled).toBe(false);
    expect(document.getElementById('btn-settings-mcp-discard').hidden).toBe(false);
    expect(parseServerBlock(serverBlockText()).url).toBe(CURSOR_URL);
    expectNoAuthHeaders(serverBlockText());
    expect(serverBlockText()).not.toContain(LIVE_HANDLE);
    expect(invokedNames()).not.toContain('rotate_cursor_ide_ticket');
  });

  it('Copy pastes the cursor URL block without issuing or rotating', async () => {
    await openMcpPanel();
    const displayed = parseServerBlock(serverBlockText());
    expect(displayed.url).toBe(`http://127.0.0.1:${MCP_PORT}/mcp/cursor`);
    expect(displayed.headers).toBeUndefined();
    expectNoAuthHeaders(serverBlockText());
    expect(serverBlockText()).not.toContain(LIVE_HANDLE);

    writeText.mockClear();
    api.invoke.mockClear();
    document.getElementById('btn-settings-mcp-copy').click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalled());
    expect(invokedNames()).toEqual([]);
    expect(parseServerBlock(writeText.mock.calls[0][0])).toEqual(displayed);
  });

  it('formats Codex as config.toml, Claude as mcp.json, and ZCode as mcp.servers', async () => {
    await openMcpPanel();
    const select = document.getElementById('settings-mcp-ticket-channel');
    select.value = 'codex';
    select.dispatchEvent(new Event('change'));
    await vi.waitFor(() =>
      expect(api.invoke).toHaveBeenCalledWith('get_mcp_ticket_view', { channel: 'codex' }),
    );
    const toml = serverBlockText();
    expect(toml).toContain('[mcp_servers.lulu-spark]');
    expect(toml).toContain(`url = "http://127.0.0.1:${MCP_PORT}/mcp/codex"`);
    expectNoAuthHeaders(toml);
    expect(toml).not.toContain(LIVE_HANDLE);
    expect(invokedNames()).not.toContain('issue_cursor_ide_ticket');

    select.value = 'claude';
    select.dispatchEvent(new Event('change'));
    await vi.waitFor(() =>
      expect(api.invoke).toHaveBeenCalledWith('get_mcp_ticket_view', { channel: 'claude' }),
    );
    const claude = JSON.parse(serverBlockText());
    expect(claude).toEqual({
      mcpServers: {
        'lulu-spark': {
          type: 'http',
          url: `http://127.0.0.1:${MCP_PORT}/mcp/claude`,
        },
      },
    });
    expect(serverBlockText()).not.toContain(LIVE_HANDLE);

    select.value = 'zcode';
    select.dispatchEvent(new Event('change'));
    await vi.waitFor(() =>
      expect(api.invoke).toHaveBeenCalledWith('get_mcp_ticket_view', { channel: 'zcode' }),
    );
    const zcode = JSON.parse(serverBlockText());
    expect(zcode).toEqual({
      mcp: {
        servers: {
          'lulu-spark': {
            type: 'http',
            url: `http://127.0.0.1:${MCP_PORT}/mcp/zcode`,
          },
        },
      },
    });
    expectNoAuthHeaders(serverBlockText());
    expect(serverBlockText()).not.toContain(LIVE_HANDLE);
    expect(invokedNames()).not.toContain('issue_cursor_ide_ticket');

    for (const channel of ['workbuddy', 'doubao']) {
      select.value = channel;
      select.dispatchEvent(new Event('change'));
      await vi.waitFor(() =>
        expect(api.invoke).toHaveBeenCalledWith('get_mcp_ticket_view', { channel }),
      );
      expect(JSON.parse(serverBlockText())).toEqual({
        url: `http://127.0.0.1:${MCP_PORT}/mcp/${channel}`,
      });
      expect(document.getElementById('settings-mcp-tickets-ide').hidden).toBe(false);
      expectNoAuthHeaders(serverBlockText());
      expect(serverBlockText()).not.toContain(LIVE_HANDLE);
    }
  });

  it('spark ticket is in the channel list and never expire the built-in ticket', async () => {
    await openMcpPanel();
    expect(document.getElementById('settings-mcp-tickets-spark').hidden).toBe(true);
    expect(document.querySelector('#settings-mcp-ticket-channel option[value="spark"]')).toBeTruthy();
    document.getElementById('settings-mcp-ticket-channel').value = 'spark';
    document.getElementById('settings-mcp-ticket-channel').dispatchEvent(new Event('change'));
    await vi.waitFor(() =>
      expect(document.getElementById('settings-mcp-spark-mask')?.textContent).toBe('••••ab12'),
    );
    expect(document.getElementById('settings-mcp-tickets-spark').hidden).toBe(false);
    expect(document.getElementById('settings-mcp-tickets-ide').hidden).toBe(true);
    expect(document.getElementById('settings-mcp-tickets-mobile').hidden).toBe(true);
    expect(document.getElementById('settings-mcp-spark-mask')?.textContent).not.toContain(
      LIVE_HANDLE,
    );
    expect(document.getElementById('btn-settings-mcp-spark-expire')).toBeNull();
    expect(document.querySelector('#settings-mcp-tickets-spark button')).toBeNull();
    expect(invokedNames()).not.toContain('revoke_mcp_slot_ticket');
  });

  it('mobile lists bound devices without expire', async () => {
    await openMcpPanel();
    document.getElementById('settings-mcp-ticket-channel').value = 'mobile';
    document.getElementById('settings-mcp-ticket-channel').dispatchEvent(new Event('change'));
    await vi.waitFor(() =>
      expect(document.getElementById('settings-mcp-device-list')?.textContent).toMatch(/Pixel/),
    );
    expect(document.getElementById('settings-mcp-tickets-mobile').hidden).toBe(false);
    expect(document.getElementById('settings-mcp-tickets-ide').hidden).toBe(true);
    expect(document.getElementById('settings-mcp-tickets-spark').hidden).toBe(true);
    expect(document.getElementById('settings-mcp-device-list')?.textContent).toMatch(/••••c4e2/);
    expect(document.querySelector('[data-mcp-device-expire]')).toBeNull();
    expect(document.querySelector('#settings-mcp-device-list button')).toBeNull();
  });

  it('shows Discard only after the IDE channel is authorized', async () => {
    await openMcpPanel();
    const discard = document.getElementById('btn-settings-mcp-discard');
    expect(discard.hidden).toBe(true);
    expect(document.getElementById('btn-settings-mcp-primary')).toBeNull();
    expect(document.getElementById('btn-settings-mcp-rotate')).toBeNull();
    expect(document.getElementById('btn-settings-mcp-spark-expire')).toBeNull();

    const fallback = api.invoke.getMockImplementation();
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_ticket_view' && (args?.channel || 'cursor') === 'cursor') {
        return { channel: 'cursor', state: 'live', handle: LIVE_HANDLE, env_var: CURSOR_ENV };
      }
      return fallback(cmd, args);
    });
    document.getElementById('settings-mcp-ticket-channel').dispatchEvent(new Event('change'));
    await vi.waitFor(() => expect(discard.hidden).toBe(false));

    api.invoke.mockClear();
    await clickId('btn-settings-mcp-discard');
    expect(api.invoke).toHaveBeenCalledWith('revoke_mcp_slot_ticket', { slot: 'cursor' });
    expect(discard.hidden).toBe(true);
    expect(parseServerBlock(serverBlockText()).url).toBe(CURSOR_URL);
  });

  it('never writes user mcp.json from Host or the panel', async () => {
    const fallback = api.invoke.getMockImplementation();
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_ticket_view' && (args?.channel || 'cursor') === 'cursor') {
        return { channel: 'cursor', state: 'live', handle: LIVE_HANDLE, env_var: CURSOR_ENV };
      }
      return fallback(cmd, args);
    });
    await openMcpPanel();
    document.getElementById('btn-settings-mcp-copy').click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalled());
    api.invoke.mockClear();
    await clickId('btn-settings-mcp-discard');

    expect(api.setConfig).not.toHaveBeenCalled();
    expect(invokedNames().every((cmd) =>
      ['revoke_mcp_slot_ticket', 'get_mcp_ticket_view'].includes(cmd),
    )).toBe(true);
    expect(settingsDialogSrc).not.toMatch(/writeFile|createWriteStream/);
    expect(settingsDialogSrc).not.toMatch(
      /homeDir|writeTextFile|~\.cursor\/mcp\.json|~\.claude\.json|~\.codex\/config\.toml/,
    );
    expect(settingsDialogSrc).not.toMatch(/issue_cursor_ide_ticket|rotate_cursor_ide_ticket/);
    expect(resultText()).not.toMatch(/wrote|written|saved.*mcp\.json/i);
  });

  it('copied server block has no Authorization header and that is not a log', async () => {
    await openMcpPanel();
    document.getElementById('btn-settings-mcp-copy').click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalled());
    const copied = writeText.mock.calls[0][0];
    expectNoAuthHeaders(copied);
    expect(copied).not.toContain(LIVE_HANDLE);
    expect(logSurfaces()).not.toContain(LIVE_HANDLE);
    expect(logSurfaces()).not.toMatch(/Bearer\s+\S+/);
  });

  it('panel logs and debug prints omit ticket secrets and full Authorization', async () => {
    await openMcpPanel();
    document.getElementById('btn-settings-mcp-copy').click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalled());
    expect(logSurfaces()).not.toContain(LIVE_HANDLE);
    expect(logSurfaces()).not.toMatch(/Authorization:\s*Bearer/i);
    expect(settingsDialogSrc).not.toMatch(/console\.\w+\([^)]*Authorization/);
    expect(settingsDialogSrc).not.toMatch(/console\.\w+\([^)]*handle/);
  });

  it('keeps the server block when clipboard write is denied', async () => {
    writeText.mockRejectedValueOnce(
      new Error(
        'The request is not allowed by the user agent or the platform in the current context, possibly because the user denied permission.',
      ),
    );
    await openMcpPanel();
    document.getElementById('btn-settings-mcp-copy').click();
    await vi.waitFor(() => expect(resultText()).toMatch(/Clipboard copy was blocked/i));
    expect(parseServerBlock(serverBlockText()).url).toBe(CURSOR_URL);
    expectNoAuthHeaders(serverBlockText());
    expect(serverBlockText()).not.toContain(LIVE_HANDLE);
    expect(resultText()).not.toMatch(/^Generate failed/i);
    expect(logSurfaces()).not.toContain(LIVE_HANDLE);
  });

  it('does not pretend mcp.json was written when discard fails', async () => {
    const fallback = api.invoke.getMockImplementation();
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_ticket_view' && (args?.channel || 'cursor') === 'cursor') {
        return { channel: 'cursor', state: 'live', handle: LIVE_HANDLE, env_var: CURSOR_ENV };
      }
      return fallback(cmd, args);
    });
    await openMcpPanel();
    expect(parseServerBlock(serverBlockText()).url).toBe(CURSOR_URL);
    api.invoke.mockClear();
    api.invoke.mockRejectedValueOnce(new Error('discard failed'));
    document.getElementById('btn-settings-mcp-discard').click();
    await vi.waitFor(() => expect(resultText()).toMatch(/fail/i));
    expect(invokedNames()).toEqual(['revoke_mcp_slot_ticket']);
    expect(invokedNames()).not.toContain('rotate_cursor_ide_ticket');
    expect(invokedNames()).not.toContain('issue_cursor_ide_ticket');
    expect(parseServerBlock(serverBlockText()).url).toBe(CURSOR_URL);
    expect(resultText()).not.toMatch(/wrote|written|saved/i);
  });

  it('keeps ticket controls and tool checkboxes on separate MCP tabs', async () => {
    await openMcpPanel();
    const tickets = document.getElementById('settings-tab-mcp-tickets');
    const tools = document.getElementById('settings-tab-mcp-tools');
    expect(tickets.classList.contains('active')).toBe(true);
    expect(tools.classList.contains('active')).toBe(false);
    expect(tickets.contains(document.getElementById('btn-settings-mcp-copy'))).toBe(true);
    expect(tickets.contains(document.getElementById('settings-mcp-channel'))).toBe(false);
    expect(tools.contains(document.getElementById('settings-mcp-channel'))).toBe(true);
    document.querySelector('#settings-panel-mcp .settings-tab[data-tab="tools"]').click();
    expect(tools.classList.contains('active')).toBe(true);
    expect(tickets.classList.contains('active')).toBe(false);
  });

  it('loads grouped tool checkboxes per /mcp channel', async () => {
    const { openSettingsDialog } = await import(
      '../../frontend/src/app-shell/commands/settings/dialog.ts'
    );
    await openSettingsDialog({ panel: 'mcp', tab: 'tools' });
    expect(api.invoke).toHaveBeenCalledWith('get_mcp_channel_tools');
    expect(document.getElementById('settings-tab-mcp-tools').classList.contains('active')).toBe(true);
    expect(document.querySelector('[data-mcp-tool="create_note"]')).toBeTruthy();
    expect(document.querySelector('[data-mcp-tool="create_note"]').checked).toBe(true);
    document.getElementById('settings-mcp-channel').value = 'mobile';
    document.getElementById('settings-mcp-channel').dispatchEvent(new Event('change'));
    expect(document.querySelector('[data-mcp-tool="create_note"]').checked).toBe(false);
    expect(document.querySelector('[data-mcp-tool="list_notes_categories"]').checked).toBe(true);
  });

  it('writes the selected channel when a tool checkbox changes', async () => {
    const { openSettingsDialog } = await import(
      '../../frontend/src/app-shell/commands/settings/dialog.ts'
    );
    await openSettingsDialog({ panel: 'mcp', tab: 'tools' });
    api.invoke.mockClear();
    document.getElementById('settings-mcp-channel').value = 'mobile';
    document.getElementById('settings-mcp-channel').dispatchEvent(new Event('change'));
    const createNote = document.querySelector('[data-mcp-tool="create_note"]');
    createNote.checked = true;
    createNote.dispatchEvent(new Event('change', { bubbles: true }));
    await vi.waitFor(() =>
      expect(api.invoke).toHaveBeenCalledWith('set_mcp_channel_tools', {
        channel: 'mobile',
        enabled: ['create_note', 'list_notes_categories', 'list_todo_tasks'],
      }),
    );
    await vi.waitFor(() =>
      expect(document.getElementById('settings-result-mcp-tools')?.textContent).toMatch(
        /Updated \/mcp\/mobile tools/,
      ),
    );
    expect(resultText()).toBe('');
    expect(api.setConfig).not.toHaveBeenCalled();
  });

  it('All and None write the current channel', async () => {
    const { openSettingsDialog } = await import(
      '../../frontend/src/app-shell/commands/settings/dialog.ts'
    );
    await openSettingsDialog({ panel: 'mcp', tab: 'tools' });
    document.getElementById('settings-mcp-channel').value = 'mobile';
    document.getElementById('settings-mcp-channel').dispatchEvent(new Event('change'));
    api.invoke.mockClear();
    document.getElementById('btn-settings-mcp-tools-select-all').click();
    await vi.waitFor(() =>
      expect(api.invoke).toHaveBeenCalledWith('set_mcp_channel_tools', {
        channel: 'mobile',
        enabled: ['create_note', 'list_notes_categories', 'list_todo_tasks'],
      }),
    );
    api.invoke.mockClear();
    document.getElementById('btn-settings-mcp-tools-deselect-all').click();
    await vi.waitFor(() =>
      expect(api.invoke).toHaveBeenCalledWith('set_mcp_channel_tools', {
        channel: 'mobile',
        enabled: [],
      }),
    );
  });

  it('paints every catalog tool checked when a channel has no saved list', async () => {
    const fallback = api.invoke.getMockImplementation();
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_channel_tools') {
        return { channels: TOOLS_SNAPSHOT.channels, groups: TOOLS_SNAPSHOT.groups };
      }
      return fallback(cmd, args);
    });
    const { openSettingsDialog } = await import(
      '../../frontend/src/app-shell/commands/settings/dialog.ts'
    );
    await openSettingsDialog({ panel: 'mcp', tab: 'tools' });
    const boxes = [...document.querySelectorAll('#settings-mcp-tool-groups input[data-mcp-tool]')];
    expect(boxes.map((el) => el.dataset.mcpTool)).toEqual([
      'create_note',
      'list_notes_categories',
      'list_todo_tasks',
    ]);
    expect(boxes.every((el) => el.checked)).toBe(true);
  });

  it('keeps an explicit empty allowlist as all unchecked', async () => {
    const fallback = api.invoke.getMockImplementation();
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_channel_tools') {
        return {
          ...TOOLS_SNAPSHOT,
          enabled: { spark: [], cursor: [], mobile: [] },
        };
      }
      return fallback(cmd, args);
    });
    const { openSettingsDialog } = await import(
      '../../frontend/src/app-shell/commands/settings/dialog.ts'
    );
    await openSettingsDialog({ panel: 'mcp', tab: 'tools' });
    const boxes = [...document.querySelectorAll('#settings-mcp-tool-groups input[data-mcp-tool]')];
    expect(boxes.length).toBe(3);
    expect(boxes.every((el) => !el.checked)).toBe(true);
  });

  it('renders the five MCP tool groups in the order the host returns them', async () => {
    const fallback = api.invoke.getMockImplementation();
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_channel_tools') return structuredClone(FIVE_GROUP_SNAPSHOT);
      return fallback(cmd, args);
    });
    const { openSettingsDialog } = await import(
      '../../frontend/src/app-shell/commands/settings/dialog.ts'
    );
    await openSettingsDialog({ panel: 'mcp', tab: 'tools' });
    const panel = () =>
      [...document.querySelectorAll('#settings-mcp-tool-groups fieldset')].map((fs) => ({
        title: fs.querySelector('legend').textContent,
        tools: [...fs.querySelectorAll('input[data-mcp-tool]')].map((el) => el.dataset.mcpTool),
      }));
    expect(panel()).toEqual([
      { title: 'Global', tools: ['search'] },
      { title: 'Workspace', tools: ['list_workspaces', 'create_workspace'] },
      { title: 'Project', tools: ['list_projects'] },
      { title: 'Document', tools: ['get_doc_file', 'create_doc', 'delete_doc'] },
      { title: 'Read Later', tools: ['get_read_later'] },
    ]);

    // A channel that exposes none of a group's tools shows no empty box for it.
    document.getElementById('settings-mcp-channel').value = 'cursor';
    document.getElementById('settings-mcp-channel').dispatchEvent(new Event('change'));
    expect(panel().map((group) => group.title)).toEqual([
      'Global',
      'Workspace',
      'Project',
      'Document',
    ]);
    expect(panel()[3].tools).toEqual(['get_doc_file', 'create_doc']);

    // All / None cover every group.
    api.invoke.mockClear();
    document.getElementById('btn-settings-mcp-tools-deselect-all').click();
    await vi.waitFor(() =>
      expect(api.invoke).toHaveBeenCalledWith('set_mcp_channel_tools', {
        channel: 'cursor',
        enabled: [],
      }),
    );
  });

  it('describes create_doc, not the retired create_note, in the panel hint', () => {
    const hint = document.querySelector('#settings-mcp-channel')?.closest('.settings-field')
      ?.textContent;
    expect(hint).toContain('create_doc');
    expect(hint).not.toContain('create_note');
  });

  it('hides tools a channel does not expose and never writes them back', async () => {
    const fallback = api.invoke.getMockImplementation();
    api.invoke.mockImplementation(async (cmd, args) => {
      if (cmd === 'get_mcp_channel_tools') {
        return {
          ...TOOLS_SNAPSHOT,
          unavailable_by_channel: { spark: [], cursor: ['create_note'], mobile: [] },
        };
      }
      return fallback(cmd, args);
    });
    const { openSettingsDialog } = await import(
      '../../frontend/src/app-shell/commands/settings/dialog.ts'
    );
    await openSettingsDialog({ panel: 'mcp', tab: 'tools' });
    expect(document.querySelector('[data-mcp-tool="create_note"]')).toBeTruthy();

    document.getElementById('settings-mcp-channel').value = 'cursor';
    document.getElementById('settings-mcp-channel').dispatchEvent(new Event('change'));
    expect(document.querySelector('[data-mcp-tool="create_note"]')).toBeNull();
    expect(document.querySelector('[data-mcp-tool="list_notes_categories"]')).toBeTruthy();

    api.invoke.mockClear();
    document.getElementById('btn-settings-mcp-tools-select-all').click();
    await vi.waitFor(() =>
      expect(api.invoke).toHaveBeenCalledWith('set_mcp_channel_tools', {
        channel: 'cursor',
        enabled: ['list_notes_categories', 'list_todo_tasks'],
      }),
    );
  });

  it('does not persist when the tool list is empty', async () => {
    const { openSettingsDialog } = await import(
      '../../frontend/src/app-shell/commands/settings/dialog.ts'
    );
    await openSettingsDialog({ panel: 'mcp', tab: 'tools' });
    await new Promise((resolve) => requestAnimationFrame(resolve));
    document.getElementById('settings-mcp-tool-groups').replaceChildren();
    expect(document.querySelector('#settings-mcp-tool-groups input[data-mcp-tool]')).toBeNull();
    api.invoke.mockClear();
    document.getElementById('settings-mcp-tool-groups').dispatchEvent(new Event('change', { bubbles: true }));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(invokedNames()).not.toContain('set_mcp_channel_tools');
  });

  it('does not walk Cursor Connect, system notifications, auth codes, discovery, or PKCE', () => {
    expect(settingsDialogSrc).not.toMatch(
      /PKCE|authorization_code|authorization code|Cursor Connect|cursor_connect|system notification/i,
    );
    expect(indexHtml).not.toMatch(
      /PKCE|authorization code|Cursor Connect|system notification/i,
    );
  });
});
