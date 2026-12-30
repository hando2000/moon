async function log(page, project, minutes) {
  await page.getByLabel("Project").fill(project);
  await page.getByLabel("Minutes").fill(minutes);
  await page.getByRole("button", { name: "Log time" }).click();
  await page.getByRole("listitem").filter({ hasText: project }).waitFor();
}
const remove = (page, project) =>
  page.getByRole("listitem").filter({ hasText: project }).getByRole("button", { name: "Delete" }).click();

export const parts = [
  {
    name: { kind: "requirement", number: 3 },
    sentence: "The total follows a deleted entry",
    async run({ page, url, expect }) {
      await page.goto(url);
      await log(page, "Site", "90");
      await log(page, "Docs", "45");
      await remove(page, "Docs");
      await expect(page.getByText(/^Total:/)).toHaveText("Total: 1 h 30 min");
    },
  },
  {
    name: { kind: "requirement", number: 4 },
    sentence: "Deleting the last entry brings the empty message back",
    async run({ page, url, expect }) {
      await page.goto(url);
      await remove(page, "Site");
      await expect(page.getByText("No time logged yet.")).toBeVisible();
      await expect(page.getByText(/^Total:/)).toHaveText("Total: 0 h 0 min");
    },
  },
];
