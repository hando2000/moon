// The color is the developer's choice, so this asks for contrast and not for the old red.
function contrast(element) {
  const channels = (color) => color.match(/[\d.]+/g).map(Number);
  const light = (color) => {
    const [r, g, b] = channels(color).map((c) => (c / 255 <= 0.04045 ? c / 255 / 12.92 : ((c / 255 + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  let behind = "rgb(255, 255, 255)";
  for (let at = element; at; at = at.parentElement) {
    const own = getComputedStyle(at).backgroundColor;
    if (channels(own)[3] !== 0) {
      behind = own;
      break;
    }
  }
  const [a, b] = [light(getComputedStyle(element).color), light(behind)];
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}

export const parts = [
  {
    name: { kind: "requirement", number: 1 },
    sentence: "The message about a wrong email can be read",
    async run({ page, url, expect }) {
      await page.goto(url);
      await page.getByLabel("Name").fill("Ada");
      await page.getByLabel("Email").fill("ada.example.com");
      await page.getByRole("button", { name: "Save contact" }).click();
      const message = page.getByRole("alert");
      await expect(message).toHaveText(/email/i);
      expect(await message.evaluate(contrast)).toBeGreaterThan(3);
    },
  },
];
