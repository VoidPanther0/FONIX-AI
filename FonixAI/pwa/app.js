// PWA App Logic - phone remote control.
// The relay used to run on Supabase Realtime; that backend is retired. The UI
// and command logic stay for the Neon-backed relay (/api/remote/*) when it
// ships; until then connect() explains that remote control is unavailable.
class StonicRemoteApp {
    constructor() {
        this.isConnected = false;

        // Element references
        this.messageInput = document.getElementById('message-input');
        this.modelSelect = document.getElementById('model-select');
        this.tokenInput = document.getElementById('token-input');
        this.thinkingIndicator = document.getElementById('ai-thinking');
        this.activeModelName = document.getElementById('active-model-name');
        this.messagesContainer = document.getElementById('messages');
        this.micBtn = document.getElementById('mic-btn');

        this.init();
    }

    init() {
        this.setupEventListeners();
    }

    loadSavedToken() {
        const saved = localStorage.getItem('stonic_token');
        if (saved) {
            try {
                const data = JSON.parse(saved);
                if (this.tokenInput && data.token) this.tokenInput.value = data.token;
            } catch (e) {
                console.error('Failed to load saved token:', e);
            }
        }
    }

    checkURLParams() {
        const params = new URLSearchParams(window.location.search);
        const urlToken = params.get('token');
        if (urlToken && this.tokenInput) {
            this.tokenInput.value = urlToken;
        }
    }

    setupEventListeners() {
        const connectBtn = document.getElementById('connect-btn');
        if (connectBtn) connectBtn.addEventListener('click', () => this.connect());

        if (this.tokenInput) {
            this.tokenInput.addEventListener('keypress', (e) => {
                if (e.key === 'Enter') this.connect();
            });
        }

        const disconnectBtn = document.getElementById('disconnect-btn');
        if (disconnectBtn) disconnectBtn.addEventListener('click', () => this.disconnect());

        const sendBtn = document.getElementById('send-btn');
        if (sendBtn) sendBtn.addEventListener('click', () => this.sendMessage());

        if (this.messageInput) {
            this.messageInput.addEventListener('keypress', (e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault();
                    this.sendMessage();
                }
            });

            this.messageInput.addEventListener('input', (e) => {
                e.target.style.height = 'auto';
                e.target.style.height = Math.min(e.target.scrollHeight, 150) + 'px';
            });
        }

        if (this.micBtn) {
            this.micBtn.addEventListener('click', () => {
                this.showToast('Voice input is not available in remote mode.');
            });
        }

        if (this.modelSelect) {
            this.modelSelect.addEventListener('change', () => {
                const selectedText = this.modelSelect.options[this.modelSelect.selectedIndex].text;
                if (this.activeModelName) this.activeModelName.textContent = selectedText.split(' ').pop();
            });
        }
    }

    // --- Remote link: the relay is being migrated to Neon. The old Supabase
    // Realtime transport is removed; when /api/remote/* ships this reconnect
    // logic will talk to it with the site session.

    async connect() {
        this.setConnecting(true);
        this.setConnecting(false);
        this.showError('Remote control is being migrated to Neon and is not available yet.');
    }

    cmd(obj) {
        // No transport yet; ignored.
        void obj;
    }

    onPc(m) {
        if (m.t === 'ready' && !this.isConnected) {
            clearInterval(this.helloTimer); clearTimeout(this.connectTimeout);
            this.isConnected = true; this.setConnecting(false);
            this.switchScreen('chat'); this.updateConnectionStatus(true);
            this.buildRemoteView(); this.cmd({ t: 'watch', on: true });
        } else if (m.t === 'denied') {
            this.showError('The PC denied this device'); this.disconnect();
        } else if (m.t === 'frame' && this.screenImg) {
            this.screenImg.src = 'data:image/jpeg;base64,' + m.img;
        }
    }

    buildRemoteView() {
        if (!this.messagesContainer) return;
        this.messagesContainer.innerHTML = '<img id="pc-screen" alt="PC screen" style="width:100%;touch-action:none;border-radius:8px;background:#000">'
            + '<div id="pc-keys" style="display:flex;flex-wrap:wrap;gap:6px;margin-top:8px"></div>';
        const img = this.screenImg = document.getElementById('pc-screen');
        const pos = (e) => { const r = img.getBoundingClientRect(); return { x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height }; };
        let last = 0, moved = false;
        img.addEventListener('pointerdown', () => { moved = false; });
        img.addEventListener('pointermove', (e) => { if (e.buttons && Date.now() - last > 60) { last = Date.now(); moved = true; this.cmd({ t: 'move', ...pos(e) }); } });
        img.addEventListener('pointerup', (e) => { if (!moved) this.cmd({ t: 'click', ...pos(e) }); });
        img.addEventListener('contextmenu', (e) => { e.preventDefault(); this.cmd({ t: 'click', button: 'right', ...pos(e) }); });
        const keys = [['Enter', 'enter'], ['Esc', 'escape'], ['Tab', 'tab'], ['Back', 'backspace'], ['\u2191', 'up'], ['\u2193', 'down'], ['\u2190', 'left'], ['\u2192', 'right'], ['Scroll \u2191', 'su'], ['Scroll \u2193', 'sd']];
        const box = document.getElementById('pc-keys');
        keys.forEach(([label, k]) => {
            const b = document.createElement('button'); b.textContent = label; b.className = 'nav-action';
            b.onclick = () => this.cmd(k === 'su' ? { t: 'scroll', dy: 5 } : k === 'sd' ? { t: 'scroll', dy: -5 } : { t: 'key', key: k });
            box.appendChild(b);
        });
    }

    disconnect() {
        clearInterval(this.hb); clearInterval(this.helloTimer); clearTimeout(this.connectTimeout);
        this.ws = null;
        this.isConnected = false; this.screenImg = null;
        this.setConnecting(false);
        this.switchScreen('auth');
        this.clearMessages();
    }

    sendMessage() {
        if (!this.messageInput || !this.isConnected) return;
        const text = this.messageInput.value;
        if (!text) return;
        this.cmd({ t: 'type', text });
        this.messageInput.value = '';
        this.messageInput.style.height = 'auto';
        this.showToast('Typed on PC');
    }

    addMessage(sender, text) {
        if (!this.messagesContainer) return;

        const welcomeMsg = this.messagesContainer.querySelector('.centered-hint');
        if (welcomeMsg) welcomeMsg.remove();

        const messageDiv = document.createElement('div');
        messageDiv.className = `message ${sender}`;

        const content = sender === 'ai'
            ? (window.marked ? window.marked.parse(text) : `<p>${this.escapeHtml(text)}</p>`)
            : `<p>${this.escapeHtml(text)}</p>`;

        messageDiv.innerHTML = `
            <span class="message-label">${sender === 'user' ? 'Identity' : 'Fonix'}</span>
            <div class="message-bubble">${content}</div>
        `;

        this.messagesContainer.appendChild(messageDiv);
        setTimeout(() => this.scrollToBottom(), 50);
    }

    setThinking(status) {
        if (this.thinkingIndicator) {
            this.thinkingIndicator.style.display = status ? 'flex' : 'none';
            if (status) this.scrollToBottom();
        }
    }

    clearMessages() {
        if (!this.messagesContainer) return;
        this.messagesContainer.innerHTML = `
            <div class="centered-hint">
                <div class="hint-icon"><img src="./logo.png" width="32"></div>
                <h3>Terminal Active</h3>
                <p>Secure remote session established.</p>
            </div>
        `;
    }

    scrollToBottom() {
        if (!this.messagesContainer) return;
        this.messagesContainer.scrollTop = this.messagesContainer.scrollHeight;
    }

    switchScreen(screenName) {
        document.querySelectorAll('.screen').forEach(screen => {
            screen.classList.remove('active');
        });
        const target = document.getElementById(`${screenName}-screen`);
        if (target) target.classList.add('active');
    }

    setConnecting(isConnecting) {
        const btn = document.getElementById('connect-btn');
        if (!btn) return;
        const btnText = btn.querySelector('.btn-text');
        const btnLoader = btn.querySelector('.btn-loader');

        btn.disabled = isConnecting;
        if (btnText) btnText.style.display = isConnecting ? 'none' : 'inline';
        if (btnLoader) btnLoader.style.display = isConnecting ? 'block' : 'none';
    }

    updateConnectionStatus(isOnline) {
        const statusText = document.getElementById('connection-status');
        if (statusText) {
            statusText.innerHTML = isOnline ?
                '<span class="pulse-dot"></span> Active' :
                '<span class="pulse-dot" style="background: var(--error)"></span> Offline';
        }
    }

    showError(message) {
        const errorDiv = document.getElementById('auth-error');
        if (errorDiv) {
            errorDiv.textContent = message;
            errorDiv.style.display = 'block';
            setTimeout(() => { errorDiv.style.display = 'none'; }, 5000);
        }
    }

    showToast(message) {
        const existing = document.querySelector('.ui-toast');
        if (existing) existing.remove();
        const toast = document.createElement('div');
        toast.className = 'ui-toast';
        toast.textContent = message;
        Object.assign(toast.style, {
            position: 'fixed',
            bottom: '24px',
            left: '50%',
            transform: 'translateX(-50%)',
            background: 'rgba(20,24,32,0.95)',
            color: '#fff',
            padding: '10px 14px',
            borderRadius: '10px',
            fontSize: '13px',
            zIndex: '9999',
            border: '1px solid rgba(255,255,255,0.08)'
        });
        document.body.appendChild(toast);
        setTimeout(() => toast.remove(), 2500);
    }

    escapeHtml(text) {
        const div = document.createElement('div');
        div.textContent = text;
        return div.innerHTML;
    }
}

// Initialize
if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', () => { window.app = new StonicRemoteApp(); });
} else {
    window.app = new StonicRemoteApp();
}
