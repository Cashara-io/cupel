import { test, expect } from "@playwright/test";
import { registerAndOnboard, uniqueEmail } from "./helpers";

// Saved answers (#274) in a space's panel: the empty state, a list with its stale marking, and deleting one.
// An agent saves them (the answer_save tool names the memories it rests on); the page only lists and deletes.
test.describe("Saved answers", () => {
  test("a space lists its saved answers, marks an out-of-date one and deletes one", async ({ page }) => {
    await registerAndOnboard(page, uniqueEmail("answers"));
    const name = `Answers ${Date.now()}`;
    const space = (await (await page.request.post("/api/tools/vault_create", { data: { name, kind: "org" } })).json()) as { id: string };
    const fact = async (text: string) =>
      ((await (await page.request.post("/api/tools/memory_write", { data: { subject_name: "Acme", subject_kind: "organisation", text, vault_id: space.id } })).json()) as { memory: { id: string } }).memory.id;
    const keep = async (question: string, answer: string, memory: string) =>
      (await page.request.post("/api/tools/answer_save", { data: { question, answer, memory_ids: [memory], vault_id: space.id } })).json() as Promise<{ id: string }>;

    // empty state first: this is what a new space shows
    await page.goto("/vaults");
    await page.getByRole("button", { name: new RegExp(`^${name}`) }).click();
    const section = page.getByRole("region", { name: "Saved answers" });
    await expect(section).toBeVisible();
    await expect(section.getByText("Nothing saved in")).toBeVisible();
    await expect(section.getByTestId("saved-answer")).toHaveCount(0);

    // two answers, then one of the facts changes: that answer goes out of date
    const june = await fact("Acme renews in June");
    const july = await fact("Acme pays in July");
    await keep("When does Acme renew?", "In June.", june);
    await keep("When does Acme pay?", "In July.", july);
    const live = (await (await page.request.post("/api/tools/recall", { data: { query: "When does Acme renew?" } })).json()) as { saved_answers?: { question: string }[] };
    expect(live.saved_answers?.map((a) => a.question)).toContain("When does Acme renew?");
    await page.request.post("/api/tools/memory_update", { data: { memory_id: june, text: "Acme renews in August" } });
    await page.reload();
    await page.getByRole("button", { name: new RegExp(`^${name}`) }).click();
    const rows = page.getByRole("region", { name: "Saved answers" }).getByTestId("saved-answer");
    await expect(rows).toHaveCount(2);
    const renew = rows.filter({ hasText: "When does Acme renew?" });
    const pay = rows.filter({ hasText: "When does Acme pay?" });
    await expect(renew.getByText("Out of date")).toBeVisible();
    await expect(pay.getByText("Out of date")).toHaveCount(0);
    await expect(pay).toContainText("Rests on 1 memory");

    // delete one behind a confirmation; cancelling keeps it
    await pay.getByRole("button", { name: /^Delete the saved answer/ }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Cancel" }).click();
    await expect(rows).toHaveCount(2);
    await pay.getByRole("button", { name: /^Delete the saved answer/ }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Delete", exact: true }).click();
    await expect(rows).toHaveCount(1);
    await expect(rows.first()).toContainText("When does Acme renew?");
    await expect.poll(async () => ((await (await page.request.get(`/api/answers?vault_id=${encodeURIComponent(space.id)}`)).json()) as { results: unknown[] }).results.length).toBe(1);

    // the one that is out of date, and the one deleted, are not returned any more
    const recall = (await (await page.request.post("/api/tools/recall", { data: { query: "When does Acme renew?" } })).json()) as { saved_answers?: unknown[] };
    expect(recall.saved_answers).toBeUndefined();
  });
});
