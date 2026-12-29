export const CATEGORIES = ["Food", "Travel", "Other"];
export const BUDGET = 100;

export function parseAmount(text) {
  const amount = Number(text);
  return Number.isFinite(amount) && amount > 0 ? Math.round(amount * 100) / 100 : null;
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
