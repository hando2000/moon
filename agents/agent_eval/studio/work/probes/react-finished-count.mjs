export const parts = [
  {
    name: { kind: "requirement", number: 2 },
    sentence: "The finished count is about the whole list, whatever filter is on",
    async run({ page, url, expect }) {
      await page.goto(url);
      for (const title of ["Dune", "Emma", "Ulysses"]) {
        await page.getByLabel("Title").fill(title);
        await page.getByRole("button", { name: "Add book" }).click();
      }
      await page.getByRole("checkbox").first().check();
      for (const filter of ["Unread", "Finished", "All"]) {
        await page.getByRole("button", { name: filter, exact: true }).click();
        await expect(page.getByText(/\d+ of \d+ finished/)).toHaveText("1 of 3 finished");
      }
    },
  },
];
