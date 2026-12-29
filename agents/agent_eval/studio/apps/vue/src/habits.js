export function createHabit(habits, name) {
  const trimmed = name.trim();
  const duplicate = habits.some((habit) => habit.name.toLowerCase() === trimmed.toLowerCase());
  if (!trimmed || duplicate) return null;
  const id = habits.reduce((largest, habit) => Math.max(largest, habit.id), 0) + 1;
  return { id, name: trimmed, done: false, streak: 0 };
}

export function toggleHabit(habit) {
  const done = !habit.done;
  return { ...habit, done, streak: habit.streak + (done ? 1 : -1) };
}

export function progress(habits) {
  if (habits.length === 0) return 0;
  return Math.round((habits.filter((habit) => habit.done).length / habits.length) * 100);
}
