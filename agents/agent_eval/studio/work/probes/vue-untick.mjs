async function start(page, url) {
  await page.goto(url);
  await page.getByLabel("Habit").fill("Walk");
  await page.getByRole("button", { name: "Add habit" }).click();
  await page.getByRole("checkbox").click();
  await page.getByText("Streak: 1").waitFor();
  await page.getByRole("checkbox").click();
}

export const parts = [
  {
    name: { kind: "requirement", number: 2 },
    sentence: "Unticking takes the streak and the green name back",
    async run({ page, url, expect }) {
      await start(page, url);
      await expect(page.getByText(/^Streak:/)).toHaveText("Streak: 0");
      await expect(page.getByText("Walk", { exact: true })).not.toHaveCSS("color", "rgb(76, 175, 80)");
    },
  },
  {
    name: { kind: "requirement", number: 3 },
    sentence: "Unticking takes the percentage back",
    async run({ page, url, expect }) {
      await start(page, url);
      await expect(page.getByText(/% done$/)).toHaveText("0% done");
    },
  },
];
