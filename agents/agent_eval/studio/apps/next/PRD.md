# Expense tracker

## Requirements

- R1: A person can add an expense with a name, an amount and a category; bad input is refused with a message.
  - Check: add "Lunch", "12.5", Food; the row reads "$12.50". An amount of 0 shows a message.
- R2: The page shows the total of the rows on screen.
  - Check: add $10 Food and $5 Travel; the total reads "$15.00".
- R3: The list can be narrowed to one category, and the total follows.
  - Check: show Travel; only the travel row remains and the total reads "$5.00".
- R4: A warning stands out once all spending passes $100, and an empty list says so.
  - Check: a new page says "No expenses yet." and "Total: $0.00"; adding $101 shows a red warning.

## Not doing

- Editing or deleting expenses.
