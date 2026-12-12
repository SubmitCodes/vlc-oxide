import { invoke } from "@tauri-apps/api/core"
import { listen } from "@tauri-apps/api/event"
import type { AppConfig, VlcConfig } from "@shared/config/app-config"
import type { OverrideDraft, OverrideListEntry, OverrideSaveResult } from "@shared/ipc/channels"
import type { DetectedMediaInfo } from "@shared/media/media.types"
import type { LastSentPresence } from "@shared/presence/presence.types"
import type {
	UpdateAvailability,
	UpdateCheckResult,
	UpdateInstallKind,
} from "@shared/updates/update.types"
import type { VlcConnectionStatus, VlcStatus } from "@shared/vlc/vlc.types"

function detectPlatform(): string {
	const ua = navigator.userAgent.toLowerCase()
	if (ua.includes("mac")) return "darwin"
	if (ua.includes("linux")) return "linux"
	return "win32"
}

function subscribeEvent<T>(eventName: string, callback: (payload: T) => void): () => void {
	let unsubscribed = false
	let unlistenFn: (() => void) | null = null

	void listen<T>(eventName, (event) => {
		if (!unsubscribed) {
			callback(event.payload)
		}
	}).then((fn) => {
		if (unsubscribed) {
			fn()
		} else {
			unlistenFn = fn
		}
	})

	return () => {
		unsubscribed = true
		unlistenFn?.()
	}
}

export const tauriApi = {
	config: {
		get: <T = AppConfig>(key?: string): Promise<T> =>
			invoke<T>("config_get", { key: key ?? null }),
		set: (key: string, value: unknown): Promise<boolean> =>
			invoke<boolean>("config_set", { key, value }),
	},
	metadata: {
		clearCache: (): Promise<{ success: boolean; message: string; filesRemoved: number }> =>
			invoke("metadata_clear_cache"),
	},
	vlc: {
		getConfig: (): Promise<VlcConfig> => invoke<VlcConfig>("vlc_config_get"),
		setupConfig: (config: VlcConfig): Promise<boolean> =>
			invoke<boolean>("vlc_config_set", { config }),
		getStatus: (forceUpdate = false): Promise<VlcStatus | null> =>
			invoke<VlcStatus | null>("vlc_status_get", { forceUpdate }),
		checkStatus: (): Promise<VlcConnectionStatus> => invoke<VlcConnectionStatus>("vlc_status_check"),
	},
	discord: {
		connect: (): Promise<boolean> => invoke<boolean>("discord_connect"),
		disconnect: (): Promise<boolean> => invoke<boolean>("discord_disconnect"),
		getStatus: (): Promise<boolean> => invoke<boolean>("discord_status"),
		updatePresence: (): Promise<boolean> => invoke<boolean>("discord_update"),
		startUpdateLoop: (): Promise<boolean> => invoke<boolean>("discord_start_loop"),
		stopUpdateLoop: (): Promise<boolean> => invoke<boolean>("discord_stop_loop"),
		reconnect: (): Promise<boolean> => invoke<boolean>("discord_reconnect"),
		getLastPresence: (): Promise<LastSentPresence> =>
			invoke<LastSentPresence>("discord_presence_last"),
	},
	media: {
		getMediaInfo: (): Promise<(VlcStatus & DetectedMediaInfo) | null> =>
			invoke<(VlcStatus & DetectedMediaInfo) | null>("media_get_info"),
	},
	image: {
		getAsDataUrl: (url: string): Promise<string | null> =>
			invoke<string | null>("image_proxy", { url }),
	},
	overrides: {
		list: (): Promise<OverrideListEntry[]> => invoke<OverrideListEntry[]>("overrides_list"),
		save: (key: string, override: OverrideDraft): Promise<OverrideSaveResult> =>
			invoke<OverrideSaveResult>("overrides_save", { key, draft: override }),
		remove: (key: string): Promise<boolean> => invoke<boolean>("overrides_delete", { key }),
	},
	app: {
		platform: detectPlatform(),
		minimize: (): Promise<void> => invoke<void>("window_minimize"),
		maximize: (): Promise<void> => invoke<void>("window_maximize"),
		close: (): Promise<void> => invoke<void>("window_close"),
		isMaximized: (): Promise<boolean> => invoke<boolean>("window_is_maximized"),
		getPlatform: (): Promise<string> => invoke<string>("system_platform"),
		isPortable: (): Promise<boolean> => invoke<boolean>("app_is_portable"),
		onMaximizedChange: (callback: (isMaximized: boolean) => void): (() => void) =>
			subscribeEvent<boolean>("window:maximized-change", callback),
	},
	update: {
		check: (): Promise<UpdateCheckResult> => invoke<UpdateCheckResult>("update_check"),
		download: (): Promise<boolean> => invoke<boolean>("update_download"),
		getStatus: (): Promise<{
			isPortable: boolean
			updateCheckInProgress: boolean
			retryCount: number
			currentVersion: string
		}> => invoke("update_status"),
		getCurrent: (): Promise<UpdateAvailability> =>
			invoke<UpdateAvailability>("update_current"),
		getInstallationType: (): Promise<UpdateInstallKind> =>
			invoke<UpdateInstallKind>("update_installation_type"),
		openReleasePage: (): Promise<void> => invoke<void>("update_open_release_page"),
		onAvailability: (callback: (availability: UpdateAvailability) => void): (() => void) =>
			subscribeEvent<UpdateAvailability>("update:availability", callback),
	},
}

export function installTauriBridge(): void {
	if (typeof window !== "undefined") {
		;(window as unknown as { api: typeof tauriApi }).api = tauriApi
	}
}

// Install immediately on module evaluation so any subsequent module import sees window.api.
installTauriBridge()

export function logToBackend(level: "info" | "warn" | "error", message: string): void {
	void invoke("log_message", { level, message }).catch(() => {})
}
