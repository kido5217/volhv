// Stub page (walking-skeleton task 7.3): the committed-blocks list from
// the read surface, in Loro trunk order, with in-flight turns rendered
// transiently and replaced by their committed block at stream end. The
// full canvas (Vue Flow) is change 3; this page proves the skeleton.

import { LORO_VERSION, SyncClient, type SubmitResult } from "./sync";

const blocksEl = document.getElementById("blocks")!;
const bannerEl = document.getElementById("banner")!;
const formEl = document.getElementById("prompt-form") as HTMLFormElement;
const inputEl = document.getElementById("prompt-text") as HTMLInputElement;
const statusEl = document.getElementById("form-status")!;
document.getElementById("crdt-version")!.textContent = `crdt ${LORO_VERSION}`;

const client = new SyncClient(
  { fetch: (input, init) => fetch(input, init), WebSocket: (url) => new WebSocket(url) },
  {
    onChange: () => render(),
    onStaleClient: (reason) => {
      bannerEl.textContent = `Stale client build (CRDT version rejected: ${reason}). Reload.`;
      bannerEl.classList.remove("hidden");
    },
    onTurnFailure: () => render(),
  },
);

// The prompt the next submitted turn continues from: the last committed
// block (the trunk tip). Root when the trunk is empty.
function trunkTip(): string | null {
  const order = client.committedOrder();
  return order.length > 0 ? order[order.length - 1]! : null;
}

function blockCard(block: { kind: string; payload: { text?: string } }): HTMLElement {
  const card = document.createElement("article");
  card.className = `block ${block.kind}`;
  const label = document.createElement("span");
  label.className = "kind";
  label.textContent = block.kind;
  const text = document.createElement("p");
  text.textContent = block.payload.text ?? JSON.stringify(block.payload);
  card.append(label, text);
  return card;
}

function liveCard(promptId: string, partial: string): HTMLElement {
  const card = document.createElement("article");
  card.className = "block live";
  const label = document.createElement("span");
  label.className = "kind";
  label.textContent = "streaming";
  const text = document.createElement("p");
  text.textContent = partial;
  const dot = document.createElement("span");
  dot.className = "pulse";
  card.append(label, text, dot);
  return card;
}

function failedCard(promptId: string): HTMLElement {
  const card = document.createElement("article");
  card.className = "block failed";
  card.dataset.promptId = promptId;
  const label = document.createElement("span");
  label.className = "kind";
  label.textContent = "failed";
  const text = document.createElement("p");
  text.textContent = "The model's turn died. The prompt stands; resubmit to retry.";
  card.append(label, text);
  return card;
}

function render(): void {
  blocksEl.replaceChildren();
  // Failed turns render right after their prompt card; hide once a real
  // response for that prompt shows up (server retried and committed).
  for (const id of client.committedOrder()) {
    const block = client.blocks.get(id);
    if (!block) continue;
    blocksEl.append(blockCard(block));
    // A turn killed by code 3 shows its failed state under the prompt.
    if (client.failedTurns.has(id)) blocksEl.append(failedCard(id));
    // In-flight turn answering this prompt: transient. Presence of the
    // ephemeral key IS the in-flight signal; the server clears the key
    // right after broadcasting the committed response (D3 order), so a
    // live card can shadow the response card for one event-loop tick at
    // stream end and then disappears — the settled state has no duplicate.
    const partial = client.turnText(id);
    if (partial !== undefined) blocksEl.append(liveCard(id, partial));
  }
}

formEl.addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const text = inputEl.value.trim();
  if (text === "") {
    statusEl.textContent = "empty";
    return;
  }
  const result: SubmitResult = await client.submit(text, trunkTip());
  if (result.ok) {
    inputEl.value = "";
    statusEl.textContent = "";
    render();
    return;
  }
  statusEl.textContent =
    result.kind === "busy"
      ? "one turn at a time — wait for the answer"
      : result.kind === "invalid"
        ? "the server rejected that prompt"
        : result.kind === "unknown-parent"
          ? "stale branch point — reload"
          : `error: ${result.detail}`;
});

void client.load().then(() => client.start());
