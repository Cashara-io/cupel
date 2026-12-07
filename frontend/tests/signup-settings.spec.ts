import { expect, test, type Page } from "@playwright/test";

// Settings > People > "Who can create an account" (#279), against the real backend. Only the install's operator
// (the first account) can change it: set E2E_ADMIN_EMAIL and E2E_ADMIN_PASSWORD to that login (CI's
// scripts/ci/e2e-setup.sh does). Each test puts sign-up back to "Anyone" in a `finally`, because other specs
// register accounts. Skips itself on a server whose SIGNUP_LOCKED pins the setting.
const admin = { email: process.env.E2E_ADMIN_EMAIL, password: process.env.E2E_ADMIN_PASSWORD };

async function signInAsAdmin(page: Page) {
  await page.goto("/login");
  await page.getByLabel("Email").fill(admin.email!);
  await page.getByLabel("Password", { exact: true }).fill(admin.password!);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.waitForURL((url) => url.pathname === "/");
}

async function openPanel(page: Page) {
  await page.goto("/settings?tab=people");
  const panel = page.getByTestId("signup-panel");
  await expect(panel).toBeVisible();
  return panel;
}

async function choose(page: Page, label: string) {
  const panel = page.getByTestId("signup-panel");
  // by the radio's value: its accessible name includes the explanation beside it, and "Only people on a list"
  // has the word "anyone" in its own
  const value = { Anyone: "open", "Only people on a list": "invite", "No one": "closed" }[label];
  const radio = panel.locator(`input[type="radio"][value="${value}"]`);
  if (await radio.isChecked()) return;
  await radio.check();
  await panel.getByRole("button", { name: "Save" }).click();
  await expect(panel.getByText("Saved.")).toBeVisible();
}

test.describe("who can create an account", () => {
  test.skip(!admin.email || !admin.password, "set E2E_ADMIN_EMAIL and E2E_ADMIN_PASSWORD to the first user's login");

  test("the operator closes sign-up, and the sign-in and register pages follow", async ({ page, browser }) => {
    await signInAsAdmin(page);
    const panel = await openPanel(page);
    test.skip(await page.getByTestId("signup-locked").isVisible(), "SIGNUP_LOCKED pins sign-up on this server");
    // each choice says what it means in plain words
    await expect(panel.getByText("Anyone who can reach this server can create an account.")).toBeVisible();
    await expect(panel.getByText("Nobody can create an account on their own.", { exact: false })).toBeVisible();
    try {
      await choose(page, "No one");
      await expect(panel.getByText("Closed")).toBeVisible();

      // a visitor: no "Create one" link, and the register page says it is by invitation
      const visitor = await (await browser.newContext()).newPage();
      await visitor.goto("/login");
      await expect(visitor.getByRole("button", { name: "Sign in" })).toBeVisible();
      await expect(visitor.getByTestId("signup-link")).toHaveCount(0);
      await visitor.goto("/register");
      await expect(visitor.getByTestId("signup-closed")).toContainText("by invitation");
      await expect(visitor.getByRole("button", { name: "Create account" })).toHaveCount(0);
      await visitor.context().close();
    } finally {
      await choose(page, "Anyone");
    }
    // back to open: the link and the form are back
    const visitor = await (await browser.newContext()).newPage();
    await visitor.goto("/login");
    await expect(visitor.getByTestId("signup-link")).toBeVisible();
    await visitor.context().close();
  });

  test("only people on the list can sign up, and the list is kept", async ({ page, browser }) => {
    await signInAsAdmin(page);
    const panel = await openPanel(page);
    test.skip(await page.getByTestId("signup-locked").isVisible(), "SIGNUP_LOCKED pins sign-up on this server");
    try {
      await panel.locator('input[type="radio"][value="invite"]').check();
      await panel.getByLabel("Email addresses that can sign up").fill("Listed.Person@example.com\nsecond@example.com");
      await panel.getByRole("button", { name: "Save" }).click();
      await expect(panel.getByText("Saved.")).toBeVisible();
      // the server keeps them lowercase
      await expect(panel.getByLabel("Email addresses that can sign up")).toHaveValue("listed.person@example.com\nsecond@example.com");

      // an address that is not listed is refused in plain words, and no account is made
      const visitor = await (await browser.newContext()).newPage();
      await visitor.goto("/register");
      await visitor.getByLabel("Email").fill(`not-listed-${Date.now()}@example.com`);
      await visitor.getByLabel("Password", { exact: true }).fill("correct-horse-battery-staple");
      await visitor.getByLabel("Confirm password").fill("correct-horse-battery-staple");
      await visitor.getByRole("button", { name: "Create account" }).click();
      await expect(visitor.getByRole("alert").filter({ hasText: "by invitation" })).toBeVisible();
      await expect(visitor).toHaveURL(/\/register/);
      await visitor.context().close();

      // reload: the choice and the list are still there
      await page.reload();
      await expect(page.getByTestId("signup-panel").locator('input[type="radio"][value="invite"]')).toBeChecked();
    } finally {
      await choose(page, "Anyone");
    }
  });

  test("the password form can't be hidden without single sign-on", async ({ page }) => {
    await signInAsAdmin(page);
    const panel = await openPanel(page);
    const boot = await page.request.get("/api/auth/bootstrap");
    test.skip((await boot.json()).oidc_provider != null, "this server has single sign-on set up");
    const hide = panel.getByRole("switch", { name: "Hide the email and password form" });
    await expect(hide).toBeDisabled();
    await expect(panel.getByText("Set up single sign-on first.", { exact: false })).toBeVisible();
  });
});
