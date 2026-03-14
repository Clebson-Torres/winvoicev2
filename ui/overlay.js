const invoke = window.__TAURI__?.core?.invoke;
const listen = window.__TAURI__?.event?.listen;

const overlayMessages = document.getElementById("overlayMessages");

let syncTimer = null;

function safeInvoke(command, payload = {}) {
  if (!invoke) {
    throw new Error("API do Tauri indisponivel nesta execucao.");
  }

  return invoke(command, payload);
}

function summarizeActionSteps(actionPayload) {
  if (!actionPayload?.action && !actionPayload?.kind) {
    return [];
  }

  const action = actionPayload.action || actionPayload;
  switch (action.kind) {
    case "abrir_site":
      return [`abrir ${action.site_key} no navegador padrao`];
    case "pesquisar_web":
      return [`pesquisar na web: ${action.query}`];
    case "abrir_url_allowlisted":
      return [`abrir URL validada: ${action.url}`];
    default:
      return ["executar acao validada pelo backend"];
  }
}

function buildMessages(snapshot) {
  const state = snapshot.voice_state || snapshot.state || "stopped";
  const plannedAction = snapshot.planned_action || snapshot.last_action;
  const transcript =
    plannedAction?.raw_input?.trim() ||
    (snapshot.last_transcript?.stage === "command"
      ? snapshot.last_transcript.text?.trim()
      : "");
  const actionSteps = summarizeActionSteps(plannedAction);
  const resultMessage = snapshot.final_result?.message || snapshot.last_result?.message;
  const errorMessage = snapshot.last_error?.message;
  const messages = [];

  if (state === "listening_command") {
    messages.push({
      role: "system",
      body: "ouvindo...",
    });
  }

  if (transcript) {
    messages.push({
      role: "assistant",
      body: `eu entendi: "${transcript}"`,
    });
  }

  if (actionSteps.length > 0) {
    messages.push({
      role: "assistant",
      body: "processando pedido:",
      steps: actionSteps,
    });
  }

  if (state === "awaiting_confirmation") {
    messages.push({
      role: "system",
      body: "aguardando sua confirmacao por voz...",
    });
  }

  if (state === "executing") {
    messages.push({
      role: "assistant",
      body: "executando agora...",
    });
  }

  if (errorMessage) {
    messages.push({
      role: "assistant",
      tone: "error",
      body: errorMessage,
    });
  } else if (resultMessage) {
    messages.push({
      role: "assistant",
      tone: "success",
      body: resultMessage,
    });
  }

  if (messages.length === 0) {
    messages.push({
      role: "system",
      body: "aguardando hotword...",
    });
  }

  return messages;
}

function renderMessage(message) {
  const article = document.createElement("article");
  article.className = `overlay-message overlay-message-${message.role}`;
  if (message.tone) {
    article.dataset.tone = message.tone;
  }

  const body = document.createElement("p");
  body.className = "overlay-message-body";
  body.textContent = message.body;
  article.appendChild(body);

  if (message.steps?.length) {
    const list = document.createElement("ol");
    list.className = "overlay-message-steps";
    message.steps.forEach((stepText) => {
      const item = document.createElement("li");
      item.textContent = stepText;
      list.appendChild(item);
    });
    article.appendChild(list);
  }

  return article;
}

function renderSnapshot(snapshot) {
  const messages = buildMessages(snapshot);
  overlayMessages.replaceChildren(...messages.map(renderMessage));
}

async function syncSnapshot() {
  try {
    const snapshot = await safeInvoke("get_runtime_snapshot");
    renderSnapshot(snapshot);
  } catch (error) {
    overlayMessages.replaceChildren(
      renderMessage({
        role: "assistant",
        tone: "error",
        body: String(error),
      })
    );
  }
}

function scheduleSync(delayMs = 80) {
  window.clearTimeout(syncTimer);
  syncTimer = window.setTimeout(() => {
    void syncSnapshot();
  }, delayMs);
}

async function registerListeners() {
  if (!listen) {
    return;
  }

  const unlistenCallbacks = await Promise.all([
    listen("runtime/snapshot", (event) => renderSnapshot(event.payload)),
    listen("voice/status", () => scheduleSync()),
    listen("voice/transcript", () => scheduleSync()),
    listen("voice/proposed_action", () => scheduleSync()),
    listen("voice/result", () => scheduleSync()),
    listen("voice/error", () => scheduleSync()),
  ]);

  window.addEventListener("beforeunload", () => {
    unlistenCallbacks.forEach((unlisten) => {
      if (typeof unlisten === "function") {
        unlisten();
      }
    });
  });
}

async function bootstrap() {
  if (!invoke) {
    overlayMessages.replaceChildren(
      renderMessage({
        role: "assistant",
        tone: "error",
        body: "API do Tauri indisponivel nesta execucao.",
      })
    );
    return;
  }

  await registerListeners();
  await syncSnapshot();
}

void bootstrap();
