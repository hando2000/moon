"use client";

import { useState } from "react";
import { BUDGET, CATEGORIES, formatAmount, inCategory, parseAmount, total } from "../lib/expenses.js";

export default function Page() {
  const [expenses, setExpenses] = useState([]);
  const [name, setName] = useState("");
  const [amount, setAmount] = useState("");
  const [category, setCategory] = useState(CATEGORIES[0]);
  const [filter, setFilter] = useState("All");
  const [error, setError] = useState("");
  const shown = inCategory(expenses, filter);
  const spent = total(expenses);

  function submit(event) {
    event.preventDefault();
    const value = parseAmount(amount);
    if (!name.trim() || value === null) {
      setError("Enter a name and an amount above zero.");
      return;
    }
    setExpenses([...expenses, { id: expenses.length + 1, name: name.trim(), amount: value, category }]);
    setName("");
    setAmount("");
    setError("");
  }

  return (
    <main>
      <h1>Expenses</h1>
      <form onSubmit={submit}>
        <input aria-label="Name" placeholder="What" value={name} onChange={(event) => setName(event.target.value)} />
        <input aria-label="Amount" placeholder="0.00" value={amount} onChange={(event) => setAmount(event.target.value)} />
        <select aria-label="Category" value={category} onChange={(event) => setCategory(event.target.value)}>
          {CATEGORIES.map((option) => (
            <option key={option}>{option}</option>
          ))}
        </select>
        <button type="submit">Add expense</button>
      </form>
      {error && <p role="alert" className="error">{error}</p>}
      <label>
        Show{" "}
        <select aria-label="Show" value={filter} onChange={(event) => setFilter(event.target.value)}>
          {["All", ...CATEGORIES].map((option) => (
            <option key={option}>{option}</option>
          ))}
        </select>
      </label>
      {shown.length === 0 ? (
        <p className="empty">{expenses.length === 0 ? "No expenses yet." : `Nothing under ${filter}.`}</p>
      ) : (
        <table>
          <tbody>
            {shown.map((expense) => (
              <tr key={expense.id}>
                <td>{expense.name}</td>
                <td className="category">{expense.category}</td>
                <td className="amount">{formatAmount(expense.amount)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <p data-testid="total" className="total">Total: {formatAmount(total(shown))}</p>
      {spent > BUDGET && <p className="warning">Over the {formatAmount(BUDGET)} budget</p>}
    </main>
  );
}
