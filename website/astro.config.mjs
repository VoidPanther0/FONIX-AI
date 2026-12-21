// @ts-check
import { defineConfig } from 'astro/config';

import tailwindcss from '@tailwindcss/vite';

// Single place for the public site URL (canonical / OG URLs). Override with SITE_URL when a custom domain is live.
const SITE_URL = process.env.SITE_URL || 'https://fonix-ai-webside.sachin-sapkota-dev.workers.dev';

// https://astro.build/config
export default defineConfig({
  site: SITE_URL,
  // Email/password reset is gone (Google-only sign-in).
  redirects: { '/reset-password': '/login' },
  vite: {
    plugins: [tailwindcss()],
    server: {
      // allow the public Cloudflare quick-tunnel (and any dev tunnel) to reach the dev server
      allowedHosts: ['.trycloudflare.com', '.devtunnels.ms', '.loca.lt', '.ngrok-free.app']
    }
  }
});