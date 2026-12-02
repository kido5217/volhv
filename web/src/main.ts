// Stub page (walking-skeleton task 7.3): the committed-blocks list from
// the read surface, in Loro trunk order, with in-flight turns rendered
// transiently and replaced by their committed block at stream end. The
// full canvas (Vue Flow) is change 4; this page proves the skeleton.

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
  // A failed card describes that prompt's dead turn: once the branch
  // continues below the prompt — any committed child, the retry's prompt
  // block or a response — the failure is superseded and the card hides.
  const continued = new Set<string>();
  for (const block of client.blocks.values()) {
    if (block.parent !== null) continued.add(block.parent);
  }
  for (const id of client.committedOrder()) {
    const block = client.blocks.get(id);
    if (!block) continue;
    blocksEl.append(blockCard(block));
    // A turn killed by code 3 shows its failed state under the prompt.
    if (client.failedTurns.has(id) && !continued.has(id)) blocksEl.append(failedCard(id));
    // In-flight turn answering this prompt: transient. Presence of the
    // ephemeral key IS the in-flight signal — but the end-of-turn clear can
    // lose a same-millisecond LWW tie (design D2), leaving the key until
    // the TTL sweep. The render settles independently of the key: once the
    // prompt has a committed child, its turn is over and the live card
    // hides, so a duplicate never renders regardless of the tie.
    const partial = client.turnText(id);
    if (partial !== undefined && !continued.has(id)) blocksEl.append(liveCard(id, partial));
  }
}

// One in-flight submission: without this, a queued second click lands
// AFTER the first turn ends, reuses the click-time parent, and the
// server — no longer busy — commits a duplicate sibling prompt.
let submitting = false;
formEl.addEventListener("submit", async (ev) => {
  ev.preventDefault();
  if (submitting) return;
  const text = inputEl.value.trim();
  if (text === "") {
    statusEl.textContent = "empty";
    return;
  }
  submitting = true;
  let result: SubmitResult;
  try {
    // Hard deadline on the WHOLE submit (response headers and body).
    // Without it a hung request pins the guard forever and the form is
    // dead. On timeout the guard releases, but the server may already
    // have accepted the turn — say so, and never auto-resend (the
    // one-turn-at-a-time rule makes a blind resend a 409 or a duplicate).
    result = await Promise.race([
      client.submit(text, trunkTip()),
      new Promise<never>((_, reject) =>
        setTimeout(() => reject(new Error("submit-timeout")), 30_000),
      ),
    ]);
  } catch {
    statusEl.textContent = "no answer from the server — it may have accepted this prompt; check before resending";
    return;
  } finally {
    submitting = false;
  }
  if (result.ok) {
    // Clear only what was actually sent: a second prompt typed while the
    // request was in flight must survive the first one's success.
    if (inputEl.value.trim() === text) inputEl.value = "";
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

// The trunk tip is unknown until the first load resolves — submitting in
// that window would silently commit a root block detached from the branch
// it visually followed. The form waits for the first successful load.
inputEl.disabled = true;

// Initial load can fail (server restarting under an open tab, transient
// error). The WS side already retries; the read surface must not die on an
// unhandled rejection instead of booting.
async function boot(): Promise<void> {
  let retrying = false;
  for (;;) {
    try {
      await client.load();
      if (retrying) bannerEl.classList.add("hidden");
      inputEl.disabled = false;
      client.start();
      return;
    } catch {
      retrying = true;
      bannerEl.textContent = "cannot reach the server — retrying…";
      bannerEl.classList.remove("hidden");
      await new Promise((resolve) => setTimeout(resolve, 1000));
    }
  }
}
void boot();
