import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { JSDOM } from "jsdom";

const rootDir = process.cwd();
const settingsHtmlPath = path.join(rootDir, "ui", "index.html");
const settingsScriptPath = path.join(rootDir, "ui", "main.js");
const overlayHtmlPath = path.join(rootDir, "ui", "overlay.html");
const overlayScriptPath = path.join(rootDir, "ui", "overlay.js");

const baseSettings = {
  llm_provider: "ollama",
  ollama_base_url: "http://127.0.0.1:11434",
  ollama_model: "llama3.2",
  stt_engine: "whisper",
  hotword: "computador",
  global_shortcut: "ctrl+super+i",
  background_listening_enabled: true,
  close_to_tray: true,
  vosk_model_path: "C:\\models\\vosk-model-small-pt-0.3",
  whisper_model_path: "C:\\models\\whisper\\ggml-base.bin",
};

const baseSnapshot = {
  settings: baseSettings,
  listener_enabled: true,
  voice_state: "awaiting_confirmation",
  hotword_detected_at: 123,
  status_message: "Deseja que eu execute esse comando?",
  last_transcript: {
    stage: "command",
    text: "abrir o youtube",
  },
  planned_action: {
    raw_input: "abrir o youtube",
    action: {
      kind: "abrir_site",
      site_key: "youtube",
      url: "https://www.youtube.com",
    },
  },
  final_result: null,
  last_error: null,
  overlay_visible: true,
  diagnostics: {
    ollama_status: "online",
    ollama_message: "1 modelo(s) encontrados no Ollama.",
    microphone_status: "available",
    stt_engine: "whisper",
    vosk_status: "installed",
    vosk_model_path: "C:\\models\\vosk-model-small-pt-0.3",
    whisper_status: "installed",
    whisper_model_path: "C:\\models\\whisper\\ggml-base.bin",
  },
};

async function setupDom({
  htmlPath,
  scriptPath,
  mockInvoke = async () => undefined,
  mockListen = async () => () => {},
  currentWindow = {
    onCloseRequested: () => {},
    hide: async () => {},
  },
} = {}) {
  const html = await readFile(htmlPath, "utf8");
  const dom = new JSDOM(html, {
    url: "https://winvoice.local/",
    runScripts: "outside-only",
  });

  dom.window.setInterval = () => 1;
  dom.window.clearInterval = () => {};
  dom.window.setTimeout = globalThis.setTimeout;
  dom.window.clearTimeout = globalThis.clearTimeout;

  dom.window.__TAURI__ = {
    core: {
      invoke: mockInvoke,
    },
    event: {
      listen: mockListen,
    },
    window: {
      getCurrentWindow: () => currentWindow,
    },
  };

  const script = await readFile(scriptPath, "utf8");
  dom.window.eval(script);
  await new Promise((resolve) => setTimeout(resolve, 0));
  return dom;
}

test("settings screen hydrates fields and diagnostics from runtime", async () => {
  const dom = await setupDom({
    htmlPath: settingsHtmlPath,
    scriptPath: settingsScriptPath,
    mockInvoke: async (command) => {
      if (command === "load_settings") {
        return baseSettings;
      }
      if (command === "list_ollama_models") {
        return {
          status: "online",
          base_url: baseSettings.ollama_base_url,
          models: ["llama3.2"],
          message: "1 modelo(s) encontrados no Ollama.",
        };
      }
      if (command === "get_runtime_snapshot") {
        return baseSnapshot;
      }
      throw new Error(`Comando inesperado: ${command}`);
    },
  });

  const { document } = dom.window;
  assert.equal(document.getElementById("hotwordInput").value, "computador");
  assert.equal(document.getElementById("sttEngineSelect").value, "whisper");
  assert.equal(document.getElementById("ollamaModelInput").value, "llama3.2");
  assert.equal(document.getElementById("listenerStatusBadge").textContent, "ligada");
  assert.equal(document.getElementById("overlayStatusBadge").textContent, "visivel");
  assert.match(
    document.getElementById("runtimeStatusText").textContent,
    /Deseja que eu execute esse comando/
  );
  assert.match(
    document.getElementById("runtimeActionOutput").textContent,
    /"kind": "abrir_site"/
  );

  dom.window.close();
});

test("saving settings sends the configuration-only payload to the backend", async () => {
  const invokeCalls = [];
  const dom = await setupDom({
    htmlPath: settingsHtmlPath,
    scriptPath: settingsScriptPath,
    mockInvoke: async (command, payload) => {
      invokeCalls.push({ command, payload });
      if (command === "load_settings") {
        return baseSettings;
      }
      if (command === "list_ollama_models") {
        return {
          status: "online",
          base_url: baseSettings.ollama_base_url,
          models: ["llama3.2"],
          message: "1 modelo(s) encontrados no Ollama.",
        };
      }
      if (command === "get_runtime_snapshot") {
        return baseSnapshot;
      }
      if (command === "save_settings") {
        return {
          ...baseSnapshot,
          settings: payload.settings,
        };
      }
      throw new Error(`Comando inesperado: ${command}`);
    },
  });

  const { document } = dom.window;
  document.getElementById("hotwordInput").value = "jarvis";
  document.getElementById("globalShortcutInput").value = "ctrl+alt+j";
  document.getElementById("backgroundListeningCheckbox").checked = false;
  document.getElementById("saveSettingsButton").click();
  await new Promise((resolve) => setTimeout(resolve, 0));

  const saveCall = invokeCalls.find((entry) => entry.command === "save_settings");
  assert.ok(saveCall);
  assert.equal(saveCall.payload.settings.hotword, "jarvis");
  assert.equal(saveCall.payload.settings.global_shortcut, "ctrl+alt+j");
  assert.equal(saveCall.payload.settings.background_listening_enabled, false);

  dom.window.close();
});

test("listener toggle calls the background runtime command and updates the badge", async () => {
  const dom = await setupDom({
    htmlPath: settingsHtmlPath,
    scriptPath: settingsScriptPath,
    mockInvoke: async (command) => {
      if (command === "load_settings") {
        return baseSettings;
      }
      if (command === "list_ollama_models") {
        return {
          status: "online",
          base_url: baseSettings.ollama_base_url,
          models: ["llama3.2"],
          message: "1 modelo(s) encontrados no Ollama.",
        };
      }
      if (command === "get_runtime_snapshot") {
        return baseSnapshot;
      }
      if (command === "toggle_background_listening") {
        return {
          ...baseSnapshot,
          listener_enabled: false,
          settings: {
            ...baseSettings,
            background_listening_enabled: false,
          },
          overlay_visible: false,
        };
      }
      throw new Error(`Comando inesperado: ${command}`);
    },
  });

  const { document } = dom.window;
  document.getElementById("toggleListenerButton").click();
  await new Promise((resolve) => setTimeout(resolve, 0));

  assert.equal(document.getElementById("listenerStatusBadge").textContent, "desligada");
  assert.equal(document.getElementById("toggleListenerButton").textContent, "Ativar escuta");

  dom.window.close();
});

test("overlay renders a compact chat-style execution summary", async () => {
  const listeners = new Map();
  const dom = await setupDom({
    htmlPath: overlayHtmlPath,
    scriptPath: overlayScriptPath,
    mockInvoke: async (command) => {
      assert.equal(command, "get_runtime_snapshot");
      return baseSnapshot;
    },
    mockListen: async (eventName, handler) => {
      listeners.set(eventName, handler);
      return () => listeners.delete(eventName);
    },
  });

  const { document } = dom.window;
  const initialOverlayText = document.getElementById("overlayMessages").textContent;
  assert.match(initialOverlayText, /eu entendi: "abrir o youtube"/i);
  assert.match(initialOverlayText, /processando pedido:/i);
  assert.match(initialOverlayText, /abrir youtube no navegador padrao/i);
  assert.match(initialOverlayText, /aguardando sua confirmacao por voz/i);

  listeners.get("runtime/snapshot")({
    payload: {
      ...baseSnapshot,
      voice_state: "speaking_result",
      final_result: {
        message: "Acao web executada com sucesso.",
      },
    },
  });

  const finalOverlayText = document.getElementById("overlayMessages").textContent;
  assert.match(finalOverlayText, /Acao web executada com sucesso/i);

  dom.window.close();
});
