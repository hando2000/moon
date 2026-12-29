<script setup>
import { computed, ref } from "vue";
import { createHabit, progress, toggleHabit } from "./habits.js";

const habits = ref([]);
const name = ref("");
const error = ref("");
const percent = computed(() => progress(habits.value));

function add() {
  const habit = createHabit(habits.value, name.value);
  if (!habit) {
    error.value = "Type a habit you do not have yet.";
    return;
  }
  habits.value.push(habit);
  name.value = "";
  error.value = "";
}

function toggle(index) {
  habits.value[index] = toggleHabit(habits.value[index]);
}

function remove(id) {
  habits.value = habits.value.filter((habit) => habit.id !== id);
}
</script>

<template>
  <main>
    <h1>Today's habits</h1>
    <form @submit.prevent="add">
      <input v-model="name" aria-label="Habit" placeholder="New habit" />
      <button type="submit">Add habit</button>
    </form>
    <p v-if="error" class="error" role="alert">{{ error }}</p>

    <p v-if="habits.length === 0" class="empty">Nothing to track yet. Add a habit to start a streak.</p>
    <template v-else>
      <div class="meter" role="progressbar" :aria-valuenow="percent">
        <div class="fill" :style="{ width: percent + '%' }"></div>
      </div>
      <p data-testid="percent">{{ percent }}% done</p>
      <ul>
        <li v-for="(habit, index) in habits" :key="habit.id" :class="{ done: habit.done }">
          <label>
            <input type="checkbox" :checked="habit.done" @change="toggle(index)" />
            <span class="name">{{ habit.name }}</span>
          </label>
          <span class="streak">Streak: {{ habit.streak }}</span>
          <button class="remove" @click="remove(habit.id)">Remove</button>
        </li>
      </ul>
    </template>
  </main>
</template>

<style>
body { font-family: system-ui, sans-serif; margin: 0; background: #101418; color: #e8eaed; }
main { max-width: 520px; margin: 40px auto; }
form { display: flex; gap: 8px; }
input, button { font: inherit; padding: 6px 10px; }
.error { color: #ff8a80; }
.empty { color: #9aa0a6; text-align: center; padding: 32px 0; }
.meter { height: 12px; background: #2a3038; border-radius: 6px; overflow: hidden; margin-top: 16px; }
.fill { height: 100%; background: #4caf50; }
ul { list-style: none; padding: 0; }
li { display: flex; align-items: center; gap: 12px; padding: 8px 0; border-bottom: 1px solid #2a3038; }
li label { flex: 1; }
li.done .name { color: #4caf50; }
</style>
