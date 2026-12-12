import { logger } from "@renderer/lib/utils"
import type { AppConfig } from "@shared/config/app-config"
import { atom, computed } from "nanostores"

// Remove any legacy cached config from localStorage (it previously stored the
// VLC HTTP password and unbounded fileMetadata synchronously on disk).
try {
	window.localStorage?.removeItem("vlc-rpc:config")
} catch {
	// localStorage may be unavailable in restricted contexts or unit tests.
}

export const configStore = atom<AppConfig | null>(null)

export const isFirstRun = computed(configStore, (config) => {
	return config === null || config.isFirstRun === true
})

export const pausedImageStore = computed(configStore, (config) => {
	return config?.pausedImage
})

export async function loadConfig(): Promise<AppConfig | null> {
	try {
		const config = await window.api.config.get<AppConfig>()
		configStore.set(config)
		return config
	} catch (error) {
		logger.error(`Failed to load configuration: ${error}`)
		return null
	}
}

export async function saveConfig<K extends keyof AppConfig>(
	key: K,
	value: AppConfig[K],
): Promise<void> {
	try {
		await window.api.config.set(key, value)
	} catch (error) {
		logger.error(`Failed to save configuration: ${key} - ${error}`)
		// Swallowing this here would let the caller report a save that never happened.
		throw error
	}

	const currentConfig = configStore.get()
	if (currentConfig) {
		configStore.set({ ...currentConfig, [key]: value })
	}
}

export async function saveFullConfig(config: Partial<AppConfig>): Promise<void> {
	const currentConfig = configStore.get()
	const newConfig = { ...currentConfig, ...config }

	try {
		await Promise.all(
			Object.entries(config).map(([key, value]) => window.api.config.set(key, value)),
		)
		configStore.set(newConfig as AppConfig)
	} catch (error) {
		logger.error(`Failed to save full configuration: ${error}`)
		throw error
	}
}
