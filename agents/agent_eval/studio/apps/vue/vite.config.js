import vue from "@vitejs/plugin-vue";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [vue()],
  server: { port: Number(process.env.PORT) || 5173, strictPort: true, host: "127.0.0.1" },
});
