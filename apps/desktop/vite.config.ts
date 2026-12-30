import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  // 测试环境按「减弱动态效果」运行：退场副本等动效不干扰断言，动效另由专门用例覆盖
  test: { environmentOptions: { happyDOM: { settings: { device: { prefersReducedMotion: "reduce" } } } } },
  build: { target: "es2022", chunkSizeWarningLimit: 1500 },
});
