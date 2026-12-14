// Dependency-free Chrome DevTools Protocol transport. Chrome reads fd 3 and
// writes fd 4. Never log protocol frames: locations can contain credentials.
import { spawn } from 'node:child_process';
import { once } from 'node:events';

// Only messages assembled by this harness can be reported to the operator.
export class SmokeError extends Error {}

export class Chrome {
  #child;
  #pending = new Map();
  #next = 0;
  #frame = '';
  #listeners = new Map();
  #closed = false;

  constructor(binary, profile) {
    this.#child = spawn(binary, [
      // The wrapper already applies an inherited macOS sandbox. Chrome's
      // nested renderer sandbox does not start under that policy.
      '--headless=new', '--no-sandbox', '--remote-debugging-pipe', `--user-data-dir=${profile}`,
      '--no-first-run', '--no-default-browser-check', '--password-store=basic',
      '--disable-background-networking', '--disable-component-update',
      '--disable-sync', '--disable-breakpad', '--disable-domain-reliability',
      '--disable-features=MediaRouter', '--no-proxy-server', 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'ignore', 'pipe', 'pipe'] });
    this.#child.on('error', () => this.#disconnect());
    this.#child.on('exit', () => this.#disconnect());
    this.#child.stdio[3].on('error', () => this.#disconnect());
    this.#child.stdio[4].on('error', () => this.#disconnect());
    this.#child.stdio[4].on('end', () => this.#disconnect());
    this.#child.stdio[4].setEncoding('utf8');
    this.#child.stdio[4].on('data', chunk => this.#receive(chunk));
  }

  #disconnect() {
    this.#closed = true;
    for (const entry of this.#pending.values()) entry.finish(new SmokeError('Chrome pipe closed'));
  }

  #receive(chunk) {
    this.#frame += chunk;
    let end;
    while ((end = this.#frame.indexOf('\0')) !== -1) {
      let message;
      try { message = JSON.parse(this.#frame.slice(0, end)); }
      catch { this.#disconnect(); return; }
      this.#frame = this.#frame.slice(end + 1);
      if (message.id) {
        const entry = this.#pending.get(message.id);
        if (entry) entry.finish(message.error ? new SmokeError(`Chrome rejected ${entry.method}`) : null, message.result);
      } else {
        for (const listener of this.#listeners.get(message.method) ?? []) listener(message);
      }
    }
  }

  on(method, listener) {
    if (!this.#listeners.has(method)) this.#listeners.set(method, []);
    this.#listeners.get(method).push(listener);
  }

  send(method, params = {}, sessionId) {
    if (this.#closed) return Promise.reject(new SmokeError('Chrome pipe closed'));
    return new Promise((resolve, reject) => {
      const id = ++this.#next;
      const finish = (error, result) => {
        clearTimeout(timer);
        this.#pending.delete(id);
        if (error) reject(error); else resolve(result);
      };
      const timer = setTimeout(() => finish(new SmokeError(`Chrome timed out: ${method}`)), 8_000);
      this.#pending.set(id, { method, finish });
      this.#child.stdio[3].write(JSON.stringify({ id, method, params, sessionId }) + '\0');
    });
  }

  async tab(origin) {
    const { targetId } = await this.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId } = await this.send('Target.attachToTarget', { targetId, flatten: true });
    const send = (method, params) => this.send(method, params, sessionId);
    const statuses = [];
    let unexpectedRequest = false;
    let gateError = false;
    this.on('Fetch.requestPaused', message => {
      if (message.sessionId !== sessionId) return;
      const { requestId, request } = message.params;
      const allowed = URL.canParse(request.url) && new URL(request.url).origin === origin;
      if (!allowed) unexpectedRequest = true;
      send(allowed ? 'Fetch.continueRequest' : 'Fetch.failRequest', allowed
        ? { requestId } : { requestId, errorReason: 'BlockedByClient' }).catch(() => { gateError = true; });
    });
    let requests = 0;
    this.on('Network.requestWillBeSent', message => {
      if (message.sessionId !== sessionId) return;
      const url = message.params.request.url;
      if (URL.canParse(url) && new URL(url).origin === origin) requests++;
      else unexpectedRequest = true;
    });
    this.on('Network.responseReceived', message => {
      if (message.sessionId === sessionId) statuses.push(message.params.response.status);
    });
    await send('Page.enable');
    await send('Network.enable');
    return {
      statuses,
      restrictRequests: () => send('Fetch.enable', { patterns: [{ urlPattern: '*' }] }),
      checkRequests() {
        if (unexpectedRequest || gateError) throw new SmokeError('Unexpected request outside disposable origin or Chrome request-gate failure');
      },
      async navigate(url) {
        if (new URL(url).origin !== origin) throw new SmokeError('Navigation outside the disposable web origin');
        let result;
        try { result = await send('Page.navigate', { url }); }
        catch (error) {
          if (error.message !== 'Chrome timed out: Page.navigate') throw error;
          throw new SmokeError(`Chrome navigation timed out (${requests} requests, ${statuses.length} responses)`);
        }
        if (result.errorText) throw new SmokeError('Chrome navigation failed');
      },
      reload: async () => {
        // Wait for a new top-level document, not just acknowledgement of Page.reload.
        const { frameTree: { frame } } = await send('Page.getFrameTree');
        let changed = false;
        let loaded = false;
        const onFrame = message => {
          if (message.sessionId === sessionId && message.params.frame.id === frame.id &&
              message.params.frame.loaderId !== frame.loaderId) changed = true;
        };
        const onLoad = message => { if (message.sessionId === sessionId && changed) loaded = true; };
        this.on('Page.frameNavigated', onFrame);
        this.on('Page.loadEventFired', onLoad);
        try {
          await send('Page.reload', { ignoreCache: true });
          const deadline = Date.now() + 8_000;
          while (!loaded && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 50));
          if (!loaded) throw new SmokeError('Chrome did not load a new document on reload');
        } finally {
          this.#listeners.get('Page.frameNavigated').pop();
          this.#listeners.get('Page.loadEventFired').pop();
        }
      },
      async evaluate(fn, ...args) {
        const argsJSON = JSON.stringify(args);
        const reply = await send('Runtime.evaluate', {
          expression: `(${fn})(...${argsJSON})`, awaitPromise: true, returnByValue: true,
        });
        if (reply.exceptionDetails) throw new SmokeError('Browser assertion or DOM action threw');
        return reply.result.value;
      },
      async click(selector, text = null) {
        // Real browser input; no calls to the application or its API.
        const { result } = await send('Runtime.evaluate', {
          expression: `(() => {
            const text = ${JSON.stringify(text)};
            const nodes = document.querySelectorAll(${JSON.stringify(selector)});
            const el = text === null ? nodes[0] : [...nodes].find(node => node.textContent.trim() === text);
            if (!el || el.disabled) return null;
            el.scrollIntoView({ block: 'center', inline: 'center' });
            const r = el.getBoundingClientRect();
            const x = r.x + r.width / 2, y = r.y + r.height / 2;
            const hit = document.elementFromPoint(x, y);
            return el.contains(hit) ? { x, y } : null;
          })()`, returnByValue: true,
        });
        if (!result.value) throw new SmokeError('Browser click target is absent, disabled or obscured');
        await send('Input.dispatchMouseEvent', { type: 'mousePressed', button: 'left', clickCount: 1, ...result.value });
        await send('Input.dispatchMouseEvent', { type: 'mouseReleased', button: 'left', clickCount: 1, ...result.value });
      },
      async fill(selector, value) {
        const reply = await send('Runtime.evaluate', {
          expression: `(() => {
            const el = document.querySelector(${JSON.stringify(selector)});
            if (!el || el.disabled || el.readOnly) return false;
            el.focus();
            if (document.activeElement !== el) return false;
            el.select();
            return true;
          })()`, returnByValue: true,
        });
        if (!reply.result.value) throw new SmokeError('Browser input is absent or not editable');
        if (value.length) await send('Input.insertText', { text: value });
        else {
          for (const type of ['keyDown', 'keyUp']) {
            await send('Input.dispatchKeyEvent', { type, key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8 });
          }
        }
      },
    };
  }

  async close() {
    if (!this.#child.pid || this.#child.exitCode !== null || this.#child.signalCode !== null) return;
    const exit = once(this.#child, 'exit');
    const kill = setTimeout(() => this.#child.kill('SIGKILL'), 3_000);
    try {
      // Chrome normally exits without sending a result frame for Browser.close.
      if (!this.#closed) void this.send('Browser.close').catch(() => {});
      else this.#child.kill('SIGTERM');
      await exit;
    } finally { clearTimeout(kill); }
  }
}
