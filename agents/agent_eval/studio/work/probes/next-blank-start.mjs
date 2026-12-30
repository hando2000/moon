export const parts = [
  {
    name: { kind: "requirement", number: 4 },
    sentence: "A new page says that there are no expenses",
    async run({ page, url, expect }) {
      await page.goto(url, { waitUntil: "networkidle" });
      await expect(page.getByText("No expenses yet.")).toBeVisible();
      await expect(page.getByText(/^Total:/)).toHaveText("Total: $0.00");
    },
  },
];
