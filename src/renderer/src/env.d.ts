/// <reference types="vite/client" />
import type { tauriApi } from "./bridge/tauri-bridge"

declare global {
	interface Window {
		api: typeof tauriApi
	}
}
