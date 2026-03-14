const invoke = window.__TAURI__?.core?.invoke;
const listen = window.__TAURI__?.event?.listen;
const currentWindow = window.__TAURI__?.window?.getCurrentWindow?.();

const listenerStatusBadge = document.getElementById("listenerStatusBadge");
const overlayStatusBadge = document.getElementById("overlayStatusBadge");
const saveSettingsButton = document.getElementById("saveSettingsButton");
const refreshModelsButton = document.getElementById("refreshModelsButton");
const installVoskButton = document.getElementById("installVoskButton");
const installWhisperButton = document.getElementById("installWhisperButton");
const toggleListenerButton = document.getElementById("toggleListenerButton");
const refreshRuntimeButton = document.getElementById("refreshRuntimeButton");

const ollamaBaseUrlInput = document.getElementById("ollamaBaseUrlInput");
const ollamaModelSelect = document.getElementById("ollamaModelSelect");
const ollamaModelInput = document.getElementById("ollamaModelInput");
const ollamaFeedback = document.getElementById("ollamaFeedback");

const sttEngineSelect = document.getElementById("sttEngineSelect");
const hotwordInput = document.getElementById("hotwordInput");
const voskModelPathInput = document.getElementById("voskModelPathInput");
const whisperModelPathInput = document.getElementById("whisperModelPathInput");
const voskStatusText = document.getElementById("voskStatusText");
const whisperStatusText = document.getElementById("whisperStatusText");
const microphoneStatusText = document.getElementById("microphoneStatusText");

const globalShortcutInput = document.getElementById("globalShortcutInput");
const backgroundListeningCheckbox = document.getElementById("backgroundListeningCheckbox");
const closeToTrayCheckbox = document.getElementById("closeToTrayCheckbox");

const diagnosticOllama = document.getElementById("diagnosticOllama");
const diagnosticVosk = document.getElementById("diagnosticVosk");
const diagnosticWhisper = document.getElementById("diagnosticWhisper");
const diagnosticMicrophone = document.getElementById("diagnosticMicrophone");
const diagnosticOverlay = document.getElementById("diagnosticOverlay");
const runtimeStatusText = document.getElementById("runtimeStatusText");
const runtimeTranscriptOutput = document.getElementById("runtimeTranscriptOutput");
const runtimeActionOutput = document.getElementById("runtimeActionOutput");
const runtimeResultOutput = document.getElementById("runtimeResultOutput");

let latestSnapshot = null;
let runtimeSyncTimer = null;
let initializing = true;

function renderJson(target, value, fallback) {
  target.textContent = value ? JSON.stringify(value, null, 2) : fallback;
}

function setFeedback(target, message) {
  target.textContent = message;
}

function safeInvoke(command, payload = {}) {
  if (!invoke) {
    throw new Error("API do Tauri indisponivel nesta execucao.");
  }

  return invoke(command, payload);
}

function applySettingsToForm(settings, { replaceTextInputs = true } = {}) {
  if (!settings) {
    return;
  }

  if (replaceTextInputs) {
    ollamaBaseUrlInput.value = settings.ollama_base_url || "";
    hotwordInput.value = settings.hotword || "";
    globalShortcutInput.value = settings.global_shortcut || "";
    voskModelPathInput.value = settings.vosk_model_path || "";
    whisperModelPathInput.value = settings.whisper_model_path || "";
  }

  sttEngineSelect.value = settings.stt_engine || "vosk";

  backgroundListeningCheckbox.checked = Boolean(settings.background_listening_enabled);
  closeToTrayCheckbox.checked = Boolean(settings.close_to_tray);

  if (settings.ollama_model) {
    ollamaModelInput.value = settings.ollama_model;
    if ([...ollamaModelSelect.options].some((option) => option.value === settings.ollama_model)) {
      ollamaModelSelect.value = settings.ollama_model;
    }
  }
}

function renderRuntimeSnapshot(snapshot) {
  if (!snapshot) {
    return;
  }

  latestSnapshot = snapshot;

  listenerStatusBadge.textContent = snapshot.listener_enabled ? "ligada" : "desligada";
  overlayStatusBadge.textContent = snapshot.overlay_visible ? "visivel" : "oculto";
  diagnosticOllama.textContent = snapshot.diagnostics.ollama_status;
  diagnosticVosk.textContent = snapshot.diagnostics.vosk_status;
  diagnosticWhisper.textContent = snapshot.diagnostics.whisper_status;
  diagnosticMicrophone.textContent = snapshot.diagnostics.microphone_status;
  diagnosticOverlay.textContent = snapshot.overlay_visible ? "visivel" : "oculto";

  const stateLine = snapshot.listener_enabled
    ? `Escuta ativa. Estado atual: ${snapshot.voice_state}.`
    : "Escuta em background desativada.";
  runtimeStatusText.textContent = `${stateLine} ${snapshot.status_message}`;
  renderJson(
    runtimeTranscriptOutput,
    snapshot.last_transcript,
    "Nenhuma transcricao registrada."
  );
  renderJson(
    runtimeActionOutput,
    snapshot.planned_action,
    "Nenhum plano de execucao disponivel."
  );
  renderJson(
    runtimeResultOutput,
    snapshot.final_result || snapshot.last_error,
    "Nenhum resultado registrado."
  );

  setFeedback(
    voskStatusText,
    snapshot.diagnostics.vosk_status === "installed"
      ? `Modelo detectado em ${snapshot.diagnostics.vosk_model_path || "caminho automatico"}.`
      : "Nenhum modelo Vosk encontrado. Use o botao de download ou informe um caminho manual."
  );
  setFeedback(
    whisperStatusText,
    snapshot.diagnostics.whisper_status === "installed"
      ? `Modelo Whisper detectado em ${
          snapshot.diagnostics.whisper_model_path || "caminho automatico"
        }.`
      : "Nenhum modelo Whisper encontrado. Use o botao de download ou informe um caminho manual."
  );
  setFeedback(
    microphoneStatusText,
    snapshot.diagnostics.microphone_status === "available"
      ? "Microfone padrao detectado pelo sistema."
      : "Nenhum microfone padrao foi encontrado."
  );

  if (!document.activeElement || document.activeElement === document.body || initializing) {
    applySettingsToForm(snapshot.settings, { replaceTextInputs: initializing });
  } else {
    backgroundListeningCheckbox.checked = Boolean(snapshot.settings.background_listening_enabled);
    closeToTrayCheckbox.checked = Boolean(snapshot.settings.close_to_tray);
  }

  toggleListenerButton.textContent = snapshot.listener_enabled
    ? "Desativar escuta"
    : "Ativar escuta";
}

function renderModelOptions(payload) {
  const currentValue = ollamaModelInput.value.trim() || latestSnapshot?.settings?.ollama_model || "";
  ollamaModelSelect.innerHTML = "";

  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent =
    payload.models.length > 0 ? "Selecione um modelo encontrado" : "Nenhum modelo encontrado";
  ollamaModelSelect.appendChild(placeholder);

  payload.models.forEach((modelName) => {
    const option = document.createElement("option");
    option.value = modelName;
    option.textContent = modelName;
    ollamaModelSelect.appendChild(option);
  });

  if (currentValue && payload.models.includes(currentValue)) {
    ollamaModelSelect.value = currentValue;
  }
}

function collectSettings() {
  const selectedModel = ollamaModelSelect.value.trim();
  const manualModel = ollamaModelInput.value.trim();

  return {
    llm_provider: "ollama",
    ollama_base_url: ollamaBaseUrlInput.value.trim(),
    ollama_model: manualModel || selectedModel,
    stt_engine: sttEngineSelect.value.trim() || "vosk",
    hotword: hotwordInput.value.trim(),
    global_shortcut: globalShortcutInput.value.trim(),
    background_listening_enabled: backgroundListeningCheckbox.checked,
    close_to_tray: closeToTrayCheckbox.checked,
    vosk_model_path: voskModelPathInput.value.trim() || null,
    whisper_model_path: whisperModelPathInput.value.trim() || null,
  };
}

async function syncRuntimeSnapshot() {
  try {
    const snapshot = await safeInvoke("get_runtime_snapshot");
    renderRuntimeSnapshot(snapshot);
  } catch (error) {
    runtimeStatusText.textContent = String(error);
  }
}

function scheduleRuntimeSync(delayMs = 140) {
  window.clearTimeout(runtimeSyncTimer);
  runtimeSyncTimer = window.setTimeout(() => {
    void syncRuntimeSnapshot();
  }, delayMs);
}

async function loadSettingsView() {
  const settings = await safeInvoke("load_settings");
  applySettingsToForm(settings);
}

async function refreshOllamaModels() {
  setFeedback(ollamaFeedback, "Consultando o Ollama local...");
  try {
    const payload = await safeInvoke("list_ollama_models", {
      endpointOverride: ollamaBaseUrlInput.value.trim() || null,
    });
    renderModelOptions(payload);
    setFeedback(ollamaFeedback, payload.message);
  } catch (error) {
    renderModelOptions({ models: [] });
    setFeedback(ollamaFeedback, String(error));
  }
}

async function saveSettings() {
  saveSettingsButton.disabled = true;
  saveSettingsButton.textContent = "Salvando...";

  try {
    const snapshot = await safeInvoke("save_settings", {
      settings: collectSettings(),
    });
    renderRuntimeSnapshot(snapshot);
    setFeedback(ollamaFeedback, "Configuracoes salvas e aplicadas.");
    await refreshOllamaModels();
  } catch (error) {
    runtimeStatusText.textContent = String(error);
  } finally {
    saveSettingsButton.disabled = false;
    saveSettingsButton.textContent = "Salvar e aplicar";
  }
}

async function installVoskModel() {
  installVoskButton.disabled = true;
  installVoskButton.textContent = "Baixando...";

  try {
    const snapshot = await safeInvoke("install_vosk_model");
    renderRuntimeSnapshot(snapshot);
  } catch (error) {
    setFeedback(voskStatusText, String(error));
  } finally {
    installVoskButton.disabled = false;
    installVoskButton.textContent = "Baixar modelo PT-BR";
  }
}

async function installWhisperModel() {
  installWhisperButton.disabled = true;
  installWhisperButton.textContent = "Baixando...";

  try {
    const snapshot = await safeInvoke("install_whisper_model");
    renderRuntimeSnapshot(snapshot);
  } catch (error) {
    setFeedback(whisperStatusText, String(error));
  } finally {
    installWhisperButton.disabled = false;
    installWhisperButton.textContent = "Baixar Whisper Base";
  }
}

async function toggleBackgroundListening() {
  toggleListenerButton.disabled = true;
  try {
    const nextEnabled = !Boolean(latestSnapshot?.listener_enabled);
    const snapshot = await safeInvoke("toggle_background_listening", {
      enabled: nextEnabled,
    });
    renderRuntimeSnapshot(snapshot);
  } catch (error) {
    runtimeStatusText.textContent = String(error);
  } finally {
    toggleListenerButton.disabled = false;
  }
}

async function registerRuntimeListeners() {
  if (!listen) {
    return;
  }

  const unlistenCallbacks = await Promise.all([
    listen("runtime/snapshot", (event) => {
      renderRuntimeSnapshot(event.payload);
    }),
    listen("voice/status", () => scheduleRuntimeSync(90)),
    listen("voice/transcript", () => scheduleRuntimeSync(90)),
    listen("voice/proposed_action", () => scheduleRuntimeSync(90)),
    listen("voice/result", () => scheduleRuntimeSync(90)),
    listen("voice/error", () => scheduleRuntimeSync(90)),
  ]);

  window.addEventListener("beforeunload", () => {
    unlistenCallbacks.forEach((unlisten) => {
      if (typeof unlisten === "function") {
        unlisten();
      }
    });
  });
}

function bindFormEvents() {
  ollamaModelSelect.addEventListener("change", () => {
    if (ollamaModelSelect.value) {
      ollamaModelInput.value = ollamaModelSelect.value;
    }
  });

  saveSettingsButton.addEventListener("click", () => {
    void saveSettings();
  });

  refreshModelsButton.addEventListener("click", () => {
    void refreshOllamaModels();
  });

  installVoskButton.addEventListener("click", () => {
    void installVoskModel();
  });

  installWhisperButton.addEventListener("click", () => {
    void installWhisperModel();
  });

  toggleListenerButton.addEventListener("click", () => {
    void toggleBackgroundListening();
  });

  refreshRuntimeButton.addEventListener("click", () => {
    void syncRuntimeSnapshot();
  });
}

function bindCloseToTrayBehavior() {
  if (!currentWindow?.onCloseRequested) {
    return;
  }

  currentWindow.onCloseRequested(async (event) => {
    if (!closeToTrayCheckbox.checked) {
      return;
    }

    event.preventDefault();
    await currentWindow.hide();
  });
}

async function bootstrap() {
  if (!invoke) {
    runtimeStatusText.textContent = "API do Tauri indisponivel nesta execucao.";
    return;
  }

  bindFormEvents();
  bindCloseToTrayBehavior();
  await registerRuntimeListeners();

  try {
    await loadSettingsView();
    await refreshOllamaModels();
    await syncRuntimeSnapshot();
  } finally {
    initializing = false;
  }

  window.setInterval(() => {
    void syncRuntimeSnapshot();
  }, 5000);
}

void bootstrap();
