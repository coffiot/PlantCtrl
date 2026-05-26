/**
 * Toast notification service for PlantCtrl embedded web interface
 * Provides non-blocking notifications with auto-dismiss and click-to-close functionality
 */

const TOAST_container_ID = 'toast-container';
const TOAST_STYLES_KEY = 'toast-styles-injected';

interface ToastOptions {
    duration?: number;
    dismissible?: boolean;
}

interface ToastData {
    id: string;
    type: 'info' | 'success' | 'warning' | 'error';
    message: string;
    createdAt: number;
    element?: HTMLElement;
}

/**
 * Toast service for displaying notifications
 */
export class ToastService {
    private container: HTMLElement | null = null;
    private activeToasts: Map<string, ToastData> = new Map();
    private maxToasts: number = 5;
    
    // Default configuration
    private defaultDuration: number = 5000; // 5 seconds for info messages
    private errorDuration: number = 10000; // 10 seconds for error messages
    
    constructor() {
        this.init();
    }
    
    /**
     * Initialize the toast container and inject styles
     */
    private init(): void {
        this.ensureContainer();
        this.injectStyles();
    }
    
    /**
     * Get or create the toast container element
     */
    private ensureContainer(): HTMLElement {
        if (this.container) return this.container;
        
        let container = document.getElementById(TOAST_container_ID);
        if (!container) {
            container = document.createElement('div');
            container.id = TOAST_container_ID;
            container.setAttribute('role', 'region');
            container.setAttribute('aria-label', 'Notifications');
            document.body.appendChild(container);
        }
        
        this.container = container;
        return container;
    }
    
    /**
     * Inject toast styles if not already injected
     */
    private injectStyles(): void {
        if (document.querySelector(`style[data-id="${TOAST_STYLES_KEY}"]`)) {
            return;
        }
        
        const style = document.createElement('style');
        style.setAttribute('data-id', TOAST_STYLES_KEY);
        style.textContent = `
#toast-container {
  position: fixed;
  top: 16px;
  right: 16px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  z-index: 9999;
  max-width: 400px;
  pointer-events: none;
}

.toast {
  background: #fff;
  border-left: 4px solid transparent;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.15);
  border-radius: 8px;
  padding: 12px 16px;
  font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Oxygen, Ubuntu, sans-serif;
  font-size: 14px;
  line-height: 1.4;
  color: #333;
  max-width: 100%;
  pointer-events: auto;
  animation: toast-slide-in 0.3s cubic-bezier(0.4, 0, 0.2, 1),
             toast-fade-in 0.3s ease-out;
  display: flex;
  align-items: center;
  gap: 12px;
}

.toast.info {
  border-color: #3b82f6;
  background: linear-gradient(135deg, #eff6ff 0%, #dbeafe 100%);
}

.toast.success {
  border-color: #22c55e;
  background: linear-gradient(135deg, #f0fdf4 0%, #dcfce7 100%);
}

.toast.warning {
  border-color: #f59e0b;
  background: linear-gradient(135deg, #fffbeb 0%, #fef3c7 100%);
}

.toast.error {
  border-color: #ef4444;
  background: linear-gradient(135deg, #fef2f2 0%, #fee2e2 100%);
}

.toast:hover {
  transform: translateX(-2px);
  box-shadow: 0 6px 16px rgba(0, 0, 0, 0.2);
}

.toast-icon {
  flex-shrink: 0;
  font-size: 18px;
}

.toast-message {
  flex-grow: 1;
  word-wrap: break-word;
  overflow-wrap: anywhere;
}

.toast-close-btn {
  flex-shrink: 0;
  background: none;
  border: none;
  cursor: pointer;
  padding: 4px;
  margin-left: -4px;
  opacity: 0.6;
  transition: opacity 0.2s;
  color: inherit;
}

.toast-close-btn:hover {
  opacity: 1;
}

@keyframes toast-slide-in {
  from {
    transform: translateX(100%);
    opacity: 0;
  }
  to {
    transform: translateX(0);
    opacity: 1;
  }
}

@keyframes toast-fade-in {
  from {
    opacity: 0;
  }
  to {
    opacity: 1;
  }
}

@keyframes toast-dismiss {
  from {
    transform: translateX(0);
    opacity: 1;
  }
  to {
    transform: translateX(100%);
    opacity: 0;
  }
}
`;
        document.head.appendChild(style);
    }
    
    /**
     * Create a unique ID for toast messages
     */
    private generateId(): string {
        return `toast-${Date.now()}-${Math.random().toString(36).slice(2, 9)}`;
    }
    
    /**
     * Create a toast element
     */
    private createToast(type: 'info' | 'success' | 'warning' | 'error', message: string): HTMLElement {
        const div = document.createElement('div');
        div.className = 'toast';
        div.classList.add(type);
        
        // Add icon based on type
        const icon = this.getIconForType(type);
        div.innerHTML = `
            <span class="toast-icon">${icon}</span>
            <span class="toast-message">${this.escapeHtml(message)}</span>
            <button class="toast-close-btn" aria-label="Dismiss notification">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                    <line x1="18" y1="6" x2="6" y2="18"></line>
                    <line x1="6" y1="6" x2="18" y2="18"></line>
                </svg>
            </button>
        `;
        
        return div;
    }
    
    /**
     * Get icon based on toast type
     */
    private getIconForType(type: 'info' | 'success' | 'warning' | 'error'): string {
        const icons: Record<string, string> = {
            info: '<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="10"></circle><line x1="12" y1="16" x2="12" y2="12"></line><line x1="12" y1="8" x2="12.01" y2="8"></line></svg>',
            success: '<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"></path><polyline points="22 4 12 14.01 9 11.01"></polyline></svg>',
            warning: '<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M10.29 3.86L1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"></path><line x1="12" y1="9" x2="12" y2="13"></line><line x1="12" y1="17" x2="12.01" y2="17"></line></svg>',
            error: '<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="10"></circle><line x1="15" y1="9" x2="9" y2="15"></line><line x1="9" y1="9" x2="15" y2="15"></line></svg>'
        };
        return icons[type] || icons.info;
    }
    
    /**
     * Escape HTML to prevent XSS
     */
    private escapeHtml(text: string): string {
        const map: Record<string, string> = {
            '&': '&amp;',
            '<': '&lt;',
            '>': '&gt;',
            '"': '&quot;',
            "'": '&#039;'
        };
        return text.replace(/[&<>"']/g, (char) => map[char] || char);
    }
    
    /**
     * Display an info toast notification
     */
    info(message: string, options?: ToastOptions): void {
        const duration = options?.duration ?? this.defaultDuration;
        this.showToast('info', message, duration);
    }
    
    /**
     * Display a success toast notification
     */
    success(message: string, options?: ToastOptions): void {
        const duration = options?.duration ?? this.defaultDuration;
        this.showToast('success', message, duration);
    }
    
    /**
     * Display a warning toast notification
     */
    warning(message: string, options?: ToastOptions): void {
        const duration = options?.duration ?? this.defaultDuration;
        this.showToast('warning', message, duration);
    }
    
    /**
     * Display an error toast notification
     */
    error(message: string, options?: ToastOptions): void {
        console.error(`[Toast Error] ${message}`);
        const duration = options?.duration ?? this.errorDuration;
        this.showToast('error', message, duration);
    }
    
    /**
     * Show a toast notification with the given type
     */
    private showToast(type: 'info' | 'success' | 'warning' | 'error', message: string, duration: number): void {
        // Limit the number of concurrent toasts
        this.limitToasts();
        
        const id = this.generateId();
        const element = this.createToast(type, message);
        const container = this.ensureContainer();
        
        // Add to active toasts
        this.activeToasts.set(id, { id, type, message, createdAt: Date.now() });
        
        // Append to container
        container.appendChild(element);
        
        // Store reference
        this.activeToasts.get(id)!.element = element;
        
        // Set up auto-dismiss timer
        let dismissTimer: number | undefined;
        
        const scheduleDismiss = () => {
            if (duration > 0) {
                dismissTimer = window.setTimeout(() => this.dismiss(id), duration);
            }
        };
        
        // Setup click to dismiss
        const handleClick = () => {
            if (dismissTimer !== undefined) {
                window.clearTimeout(dismissTimer);
                dismissTimer = undefined;
            }
            this.dismiss(id);
        };
        
        // Setup close button handler
        const closeBtn = element.querySelector('.toast-close-btn');
        if (closeBtn) {
            closeBtn.addEventListener('click', (e) => {
                e.stopPropagation();
                handleClick();
            });
        }
        
        // Setup click on toast to dismiss
        element.addEventListener('click', handleClick);
        
        // Start timer
        scheduleDismiss();
    }
    
    /**
     * Dismiss a toast by ID
     */
    dismiss(id: string): void {
        const toastData = this.activeToasts.get(id);
        if (!toastData || !toastData.element) return;
        
        const element = toastData.element;
        
        // Add dismiss animation
        element.style.animation = 'toast-dismiss 0.2s ease-in forwards';
        
        // Remove from DOM after animation
        setTimeout(() => {
            if (element.parentElement) {
                element.parentElement.removeChild(element);
            }
            this.activeToasts.delete(id);
            
            // Ensure container exists before trying to append
            if (this.container) {
                this.moveToasts();
            }
        }, 200);
    }
    
    /**
     * Remove a toast by element reference
     */
    dismissElement(element: HTMLElement): void {
        const entries = Array.from(this.activeToasts.entries());
        for (const [id, data] of entries) {
            if (data.element === element) {
                this.dismiss(id);
                break;
            }
        }
    }
    
    /**
     * Limit the number of concurrent toasts
     */
    private limitToasts(): void {
        if (this.container && this.activeToasts.size >= this.maxToasts) {
            // Dismiss the oldest toast
            const oldestId = Array.from(this.activeToasts.keys())[0];
            if (oldestId) {
                this.dismiss(oldestId);
            }
        }
    }
    
    /**
     * Move toasts to ensure proper stacking
     */
    private moveToasts(): void {
        if (!this.container) return;
        
        // Remove any empty container
        if (this.activeToasts.size === 0) {
            if (this.container.parentElement) {
                this.container.parentElement.removeChild(this.container);
            }
            this.container = null;
        }
    }
    
    /**
     * Clear all active toasts
     */
    clear(): void {
        const ids = Array.from(this.activeToasts.keys());
        for (const id of ids) {
            this.dismiss(id);
        }
    }
    
    /**
     * Get the number of active toasts
     */
    getActiveCount(): number {
        return this.activeToasts.size;
    }
    
    /**
     * Set the maximum number of concurrent toasts
     */
    setMaxToasts(count: number): void {
        this.maxToasts = count;
        this.limitToasts();
    }
}

// Export a singleton instance
export const toast = new ToastService();
