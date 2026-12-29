export const CATEGORIES = ["Food", "Travel", "Other"];
export const BUDGET = 100;

export function parseAmount(text) {
  const amount = Number(text);
  // Checked after rounding, so that 0.004 does not become a row of $0.00.
  const rounded = Math.round(amount * 100) / 100;
  return Number.isFinite(rounded) && rounded > 0 ? rounded : null;
}

export function formatAmount(amount) {
  return `$${amount.toFixed(2)}`;
}

export function inCategory(expenses, category) {
  return category === "All" ? expenses : expenses.filter((expense) => expense.category === category);
}

export function total(expenses) {
  return expenses.reduce((sum, expense) => sum + Math.round(expense.amount * 100), 0) / 100;
}
