// Service Worker for PWA offline support (UI-only)
const CACHE_NAME = 'stonic-remote-ui-v5';
const urlsToCache = [
    './',
    './index.html',
    './style.css',
    './app.js',
    './manifest.json',
    './logo.png'
];

self.addEventListener('install', (event) => {
    event.waitUntil(
        caches.open(CACHE_NAME).then((cache) => cache.addAll(urlsToCache)).then(() => self.skipWaiting())
    );
});

self.addEventListener('fetch', (event) => {
    // Network first so a new deploy is picked up at once; cache is only the offline fallback.
    event.respondWith(
        fetch(event.request).catch(() => caches.match(event.request))
    );
});

self.addEventListener('activate', (event) => {
    event.waitUntil(
        caches.keys().then((cacheNames) => Promise.all(
            cacheNames.map((cacheName) => {
                if (cacheName !== CACHE_NAME) return caches.delete(cacheName);
                return undefined;
            })
        )).then(() => self.clients.claim())
    );
});
