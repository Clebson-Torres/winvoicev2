import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import { mkdir, readFile, rm } from "node:fs/promises";
import net from "node:net";
import path from "node:path";
import { spawn } from "node:child_process";
import webdriver from "selenium-webdriver";

const { Builder, By, Key, Capabilities, until } = webdriver;

const rootDir = process.cwd();
const appPath = path.join(rootDir, "src-tauri", "target", "debug", "winvoice.exe");
const tauriDriverPath = path.join(process.env.USERPROFILE, ".cargo", "bin", "tauri-driver.exe");
const edgeDriverPath = path.join(rootDir, "msedgedriver.exe");
const outputDir = path.join(rootDir, "output", "e2e");
const tauriStdoutPath = path.join(outputDir, "tauri-driver.stdout.log");
const tauriStderrPath = path.join(outputDir, "tauri-driver.stderr.log");
const appLogPath = path.join(outputDir, "winvoice-desktop-e2e.jsonl");
const tauriDriverPort = 4445;
const nativeDriverPort = 9516;

async function waitForPort(port, timeoutMs = 15000) {
  const startedAt = Date.now();

  while (Date.now() - startedAt < timeoutMs) {
    const isOpen = await new Promise((resolve) => {
      const socket = new net.Socket();
      socket
        .once("connect", () => {
          socket.destroy();
          resolve(true);
        })
        .once("error", () => {
          socket.destroy();
          resolve(false);
        })
        .connect(port, "127.0.0.1");
    });

    if (isOpen) {
      return;
    }

    await new Promise((resolve) => setTimeout(resolve, 250));
  }

  throw new Error(`Timeout aguardando a porta ${port}.`);
}

async function readJsonLines(filePath) {
  const content = await readFile(filePath, "utf8");
  return content
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}

async function invokeTauri(driver, command, payload = {}) {
  return driver.executeAsyncScript(
    `
      const [command, payload, done] = arguments;
      window.__TAURI__.core
        .invoke(command, payload)
        .then((result) => done({ ok: true, result }))
        .catch((error) => done({ ok: false, error: String(error) }));
    `,
    command,
    payload
  );
}

async function getRuntimeSnapshot(driver) {
  const response = await invokeTauri(driver, "get_runtime_snapshot");
  assert.equal(response.ok, true, response.error || "Falha ao obter runtime snapshot.");
  return response.result;
}

async function waitForSnapshot(driver, predicate, timeoutMs = 10000, message = "Snapshot nao atingiu o estado esperado.") {
  const startedAt = Date.now();

  while (Date.now() - startedAt < timeoutMs) {
    const snapshot = await getRuntimeSnapshot(driver);
    if (predicate(snapshot)) {
      return snapshot;
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }

  throw new Error(message);
}

async function selectSettingsWindow(driver, timeoutMs = 10000) {
  const startedAt = Date.now();

  while (Date.now() - startedAt < timeoutMs) {
    const handles = await driver.getAllWindowHandles();
    for (const handle of handles) {
      await driver.switchTo().window(handle);
      const source = await driver.getPageSource();
      if (source.includes("saveSettingsButton") || source.includes("Salvar e aplicar")) {
        return;
      }
    }

    await new Promise((resolve) => setTimeout(resolve, 250));
  }

  throw new Error("Nao foi possivel focar a janela de configuracao do WinVoice.");
}

test("desktop e2e validates the resident configuration shell and simulated execution overlay lifecycle", async () => {
  await mkdir(outputDir, { recursive: true });
  await rm(tauriStdoutPath, { force: true });
  await rm(tauriStderrPath, { force: true });
  await rm(appLogPath, { force: true });

  assert.ok(fs.existsSync(appPath), `App nao encontrada em ${appPath}`);
  assert.ok(fs.existsSync(tauriDriverPath), `tauri-driver nao encontrado em ${tauriDriverPath}`);
  assert.ok(fs.existsSync(edgeDriverPath), `msedgedriver nao encontrado em ${edgeDriverPath}`);

  const stdoutStream = fs.createWriteStream(tauriStdoutPath, { flags: "a" });
  const stderrStream = fs.createWriteStream(tauriStderrPath, { flags: "a" });

  const tauriDriver = spawn(
    tauriDriverPath,
    [
      "--port",
      String(tauriDriverPort),
      "--native-port",
      String(nativeDriverPort),
      "--native-driver",
      edgeDriverPath,
    ],
    {
      cwd: rootDir,
      env: {
        ...process.env,
        WINVOICE_LOG_PATH: appLogPath,
        WINVOICE_TTS_MODE: "silent",
      },
      stdio: ["ignore", "pipe", "pipe"],
    }
  );

  tauriDriver.stdout.pipe(stdoutStream);
  tauriDriver.stderr.pipe(stderrStream);

  let driver;

  try {
    await waitForPort(tauriDriverPort);

    const capabilities = new Capabilities();
    capabilities.setBrowserName("wry");
    capabilities.set("tauri:options", { application: appPath });

    driver = await new Builder()
      .usingServer(`http://127.0.0.1:${tauriDriverPort}`)
      .withCapabilities(capabilities)
      .build();

    await selectSettingsWindow(driver);

    const hotwordInput = await driver.wait(until.elementLocated(By.css("#hotwordInput")), 10000);
    const saveSettingsButton = await driver.findElement(By.css("#saveSettingsButton"));
    const listenerBadge = await driver.findElement(By.css("#listenerStatusBadge"));

    await hotwordInput.sendKeys(Key.chord(Key.CONTROL, "a"), Key.DELETE, "computador");
    await saveSettingsButton.click();

    await driver.wait(
      async () => (await listenerBadge.getText()).toLowerCase().includes("desligada"),
      10000
    );

    let response = await invokeTauri(driver, "start_voice_loop_simulated");
    assert.equal(response.ok, true);

    response = await invokeTauri(driver, "simulate_voice_input", { text: "computador" });
    assert.equal(response.ok, true);
    let snapshot = await waitForSnapshot(
      driver,
      (value) =>
        value.overlay_visible === true &&
        value.voice_state === "listening_command" &&
        value.status_message.includes("O que voce deseja que eu faca?"),
      10000
    );
    assert.equal(snapshot.overlay_visible, true);

    response = await invokeTauri(driver, "simulate_voice_input", { text: "abrir o youtube" });
    assert.equal(response.ok, true);
    snapshot = await waitForSnapshot(
      driver,
      (value) =>
        value.voice_state === "awaiting_confirmation" &&
        value.status_message.includes("Deseja que eu execute esse comando?"),
      10000
    );
    assert.equal(snapshot.planned_action.action.kind, "abrir_site");

    response = await invokeTauri(driver, "simulate_voice_input", { text: "sim" });
    assert.equal(response.ok, true);
    snapshot = await waitForSnapshot(
      driver,
      (value) =>
        value.final_result?.message === "Acao web executada com sucesso." ||
        value.status_message.includes("Diga 'computador' para ativar novamente."),
      10000
    );
    assert.equal(snapshot.final_result?.message, "Acao web executada com sucesso.");
    await waitForSnapshot(
      driver,
      (value) => value.overlay_visible === false,
      12000
    );

    response = await invokeTauri(driver, "simulate_voice_input", { text: "computador" });
    assert.equal(response.ok, true);
    await waitForSnapshot(
      driver,
      (value) => value.overlay_visible === true && value.voice_state === "listening_command",
      10000
    );

    response = await invokeTauri(driver, "simulate_voice_input", {
      text: "abrir o site https://example.com",
    });
    assert.equal(response.ok, true);
    snapshot = await waitForSnapshot(
      driver,
      (value) => value.last_error?.message === "Dominio fora da allowlist.",
      10000
    );
    assert.equal(snapshot.last_error.message, "Dominio fora da allowlist.");
    await waitForSnapshot(
      driver,
      (value) => value.overlay_visible === false,
      12000
    );

    const logEntries = await readJsonLines(appLogPath);
    assert.ok(logEntries.some((entry) => entry.event === "voice.hotword.detected"));
    assert.ok(logEntries.some((entry) => entry.event === "voice.confirmation.accepted"));
    assert.ok(
      logEntries.some(
        (entry) =>
          entry.event === "browser.preview.rejected" &&
          entry.details === "Dominio fora da allowlist."
      )
    );
  } finally {
    if (driver) {
      await driver.quit();
    }

    tauriDriver.kill();
    stdoutStream.end();
    stderrStream.end();
  }
});
