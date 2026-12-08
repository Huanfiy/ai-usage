import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  plugins: [vue()],
  server: {
    port: 5173,
    proxy: {
      '/v1': process.env.VITE_API_URL || 'http://127.0.0.1:3847',
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
  },
})
