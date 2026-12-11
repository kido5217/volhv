// @vitest-environment jsdom
import { expect, test } from "vitest";
import mermaid from "mermaid";
test("real mermaid invalid source rejects early?", async () => {
  mermaid.initialize({ startOnLoad: false, securityLevel: "strict", htmlLabels: false });
  try {
    await mermaid.render("z1", "this is % not a graph ]][[");
    expect.fail("resolved (no throw)");
  } catch (e) {
    expect.fail(`rejected: ${(e as Error).message.split("\n")[0]?.slice(0, 120)}`);
  }
});
