import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { createServer } from "vite";

const chrome = process.env.GMM_TEST_CHROME ?? (process.platform === "darwin"
  ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
  : process.platform === "win32"
    ? "C:/Program Files/Google/Chrome/Application/chrome.exe"
    : "google-chrome");
const profile = await mkdtemp(join(tmpdir(), "gmm-inspector-viewport-"));
let server;
let browser;
let socket;

async function until(read, label) {
  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    const result = await read();
    if (result) return result;
    await delay(50);
  }
  throw new Error(`Timed out: ${label}`);
}

try {
  server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false, hmr: false } });
  await server.listen();
  const url = server.resolvedUrls.local[0] + "src/test/viewport/inspector.html";
  browser = spawn(chrome, [
    "--headless", "--no-first-run", "--no-default-browser-check", "--disable-background-networking",
    "--remote-debugging-port=0", `--user-data-dir=${profile}`, "about:blank",
  ], { stdio: "ignore" });
  let launchError;
  browser.on("error", (error) => { launchError = error; });
  const port = await until(async () => {
    if (launchError) throw launchError;
    const active = await readFile(join(profile, "DevToolsActivePort"), "utf8").catch(() => "");
    return active.split("\n")[0];
  }, "Chrome debugging port");
  const pages = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  socket = new WebSocket(pages.find((page) => page.type === "page").webSocketDebuggerUrl);
  await once(socket, "open");
  let nextId = 0;
  const waiting = new Map();
  socket.addEventListener("message", (message) => {
    const reply = JSON.parse(message.data);
    waiting.get(reply.id)?.(reply);
  });
  const call = (method, params = {}) => new Promise((resolve, reject) => {
    const id = ++nextId;
    const timeout = setTimeout(() => {
      waiting.delete(id);
      reject(new Error(`CDP timed out: ${method}`));
    }, 15_000);
    waiting.set(id, (reply) => {
      clearTimeout(timeout);
      waiting.delete(id);
      if (reply.error) reject(new Error(reply.error.message));
      else resolve(reply.result);
    });
    socket.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression) => {
    const result = await call("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
    return result.result.value;
  };
  const rect = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect().toJSON()`);
  const row = (id) => `[data-mod-id="mod-${id}"]`;
  const key = async (name, code) => {
    await call("Input.dispatchKeyEvent", { type: "rawKeyDown", key: name, code: name, windowsVirtualKeyCode: code });
    await call("Input.dispatchKeyEvent", { type: "keyUp", key: name, code: name, windowsVirtualKeyCode: code });
  };
  const click = async (selector) => {
    await evaluate(`document.querySelector(${JSON.stringify(selector)}).scrollIntoView({block:"center"})`);
    const box = await rect(selector);
    const x = box.left + box.width / 2;
    const y = box.top + box.height / 2;
    assert(await evaluate(`document.querySelector(${JSON.stringify(selector)}).contains(document.elementFromPoint(${x},${y}))`), `Pointer target is visible: ${selector}`);
    await call("Input.dispatchMouseEvent", { type: "mousePressed", button: "left", clickCount: 1, x, y });
    await call("Input.dispatchMouseEvent", { type: "mouseReleased", button: "left", clickCount: 1, x, y });
  };
  const assertVisibleSelection = async (id, width, height) => {
    await until(() => evaluate(`document.querySelector(".mod-detail-panel h2")?.textContent === "Mod ${id}"`), `Mod ${id} detail`);
    const panel = await rect(".mod-detail-panel");
    const heading = await rect(".mod-detail-panel h2");
    const author = await rect(".mod-detail-panel__facts > div:nth-child(2) dd");
    const close = await rect(".mod-detail-panel button");
    const list = await rect(".mod-workspace__list");
    const footer = await rect(".status-bar");
    assert(panel.width >= 240, `Readable inspector at ${width}×${height}: ${panel.width}px`);
    assert(panel.left >= 0 && panel.right <= width && panel.top >= 0 && panel.bottom <= footer.top, `Inspector fits above footer: ${JSON.stringify(panel)}`);
    assert(heading.top >= 0 && heading.bottom <= footer.top, "Selected Mod heading immediately visible");
    assert(author.top >= heading.bottom && author.bottom <= panel.bottom, "Selected Mod author immediately visible");
    assert.equal(await evaluate('document.querySelector(".mod-detail-panel__facts > div:nth-child(2) dd").textContent'), `Author ${id}`);
    assert(close.top >= 0 && close.bottom <= footer.top, "Close action immediately visible");
    assert(await evaluate(`document.querySelector(".mod-detail-panel").contains(document.elementFromPoint(${heading.left + 2},${heading.top + 2}))`), "Inspector heading is unobscured");
    if (width === 1100) assert(panel.left >= list.right && list.width >= 400, "Default inspector beside the live list");
    else assert(panel.right <= list.left, "Narrow drawer leaves every Mod control unobscured");
    return { listWidth: list.width, panelWidth: panel.width };
  };

  for (const [width, height] of [[1100, 760], [900, 600]]) {
    await call("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    await call("Page.navigate", { url: `${url}?width=${width}` });
    await until(() => evaluate(`location.search === "?width=${width}" && document.querySelectorAll(".mods__row").length === 40`), "40 Mods loaded");
    assert.equal(await evaluate('document.querySelector("[role=alert]")?.textContent ?? ""'), "", "Fixture has no unexpected error notice");
    assert.equal(await evaluate('document.documentElement.scrollWidth'), width, "No horizontal document overflow");
    const closedList = await rect(".mod-workspace__list");
    await click(`${row(1)} strong`);
    const opened = await assertVisibleSelection(1, width, height);
    if (width === 900) assert.equal(opened.listWidth, closedList.width, "Drawer does not displace Mod list");
    assert.equal(await evaluate('document.activeElement.dataset.modId'), "mod-1");
    await key("ArrowDown", 40);
    assert.equal(await evaluate('document.activeElement.dataset.modId'), "mod-2");
    await assertVisibleSelection(2, width, height);
    await key("End", 35);
    assert.equal(await evaluate('document.activeElement.dataset.modId'), "mod-40");
    await assertVisibleSelection(40, width, height);
    await key("F6", 117);
    await until(() => evaluate('document.activeElement.getAttribute("aria-label") === "Close Mod details"'), "F6 focuses inspector");
    await key("Escape", 27);
    assert.equal(await evaluate('document.activeElement.dataset.modId'), "mod-40");
    assert.equal(await evaluate('document.querySelector(".mod-detail-panel") === null'), true);
    await key("F6", 117);
    await assertVisibleSelection(40, width, height);
    await until(() => evaluate('document.activeElement.getAttribute("aria-label") === "Close Mod details"'), "F6 reopens and focuses inspector");
    await key("Escape", 27);
    assert.equal(await evaluate('document.activeElement.dataset.modId'), "mod-40");
    await key("Home", 36);
    await assertVisibleSelection(1, width, height);
    await click(".mod-detail-panel button");
    assert.equal(await evaluate('document.activeElement.dataset.modId'), "mod-1");
    await key("Enter", 13);
    await assertVisibleSelection(1, width, height);
    await click(".game-tabs__tab:nth-child(2)");
    await until(() => evaluate('document.querySelector(".game-header h1")?.textContent === "Honkai: Star Rail"'), "Switch Game while inspector open");
    assert.equal(await evaluate('document.querySelector(".mod-detail-panel h2")?.textContent'), "Mod details");
    assert.equal(await evaluate('document.querySelector(".mod-detail-panel__facts") === null'), true, "Previous Game detail retired");
    console.log(`${width}×${height}: list ${Math.round(opened.listWidth)}px, inspector ${Math.round(opened.panelWidth)}px, heading on-screen; mouse/arrow/End/Home, F6/Escape, pointer close and Game switch passed`);
  }
} finally {
  if (browser && browser.exitCode === null && browser.signalCode === null && browser.pid) {
    const exited = once(browser, "exit");
    if (socket?.readyState === WebSocket.OPEN) {
      // Close only the isolated Chrome instance launched by this test.
      socket.send(JSON.stringify({ id: 0, method: "Browser.close" }));
      await Promise.race([exited, delay(3000)]);
    }
    if (browser.exitCode === null && browser.signalCode === null) browser.kill();
    await exited;
  }
  socket?.close();
  await server?.close();
  await rm(profile, { recursive: true, force: true, maxRetries: 5 });
}
