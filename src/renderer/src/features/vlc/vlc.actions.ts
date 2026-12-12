import {
	needsMediaInfoRefresh,
	refreshMediaInfo,
	updateFromVlcStatus,
} from "@renderer/features/media/media.actions"
import { logger } from "@renderer/lib/utils"
import { configStore } from "@renderer/stores/config.store"
import type { VlcConfig } from "@shared/config/app-config"
import { DEFAULT_CONFIG } from "@shared/config/defaults"
import { vlcConfigStore, vlcConnectionReasonStore, vlcStatusStore } from "./vlc.store"

const CONNECTED_POLL_MS = 2000
const DISCONNECTED_POLL_MS = 5000

let pollTimer: ReturnType<typeof setTimeout> | null = null
let pollingActive = false
let pollInFlight = false
let visibilityListenerBound = false

export async function loadVlcConfig(): Promise<VlcConfig | null> {
	try {
		const config = await window.api.vlc.getConfig()
		vlcConfigStore.set(config)
		return config
	} catch (error) {
		logger.error(`Failed to load VLC configuration: ${error}`)
		return null
	}
}

export async function saveVlcConfig(config: VlcConfig): Promise<VlcConfig | null> {
	try {
		vlcStatusStore.set("connecting")
		const success = await window.api.vlc.setupConfig(config)

		if (success) {
			const updatedConfig = await window.api.vlc.getConfig()
			vlcConfigStore.set(updatedConfig)

			const currentAppConfig = configStore.get()
			if (currentAppConfig) {
				configStore.set({ ...currentAppConfig, vlc: updatedConfig })
			}

			await checkVlcConnection()
			startStatusPolling()
			return updatedConfig
		}
		vlcStatusStore.set("error")
		logger.error("Failed to save VLC configuration")
		return null
	} catch (error) {
		vlcStatusStore.set("error")
		logger.error(`Error saving VLC configuration: ${error}`)
		return null
	}
}

export async function checkVlcConnection(): Promise<boolean> {
	try {
		const status = await window.api.vlc.checkStatus()
		vlcConnectionReasonStore.set(status.reason)

		if (status.isRunning) {
			vlcStatusStore.set("connected")
			return true
		}
		vlcStatusStore.set("disconnected")
		updateFromVlcStatus(null)

		return false
	} catch (error) {
		vlcStatusStore.set("error")
		vlcConnectionReasonStore.set(null)
		logger.error(`Error checking VLC connection: ${error}`)
		return false
	}
}

/**
 * vlcrc is only read when VLC starts, so this cannot make a running VLC pick the change up:
 * the caller still has to tell the user to restart it.
 */
export async function repairVlcConfig(): Promise<boolean> {
	const current = vlcConfigStore.get() ?? DEFAULT_CONFIG.vlc
	return (await saveVlcConfig({ ...current, httpEnabled: true })) !== null
}

function scheduleNextPoll(): void {
	if (!pollingActive || document.visibilityState === "hidden") return
	if (pollTimer !== null) {
		clearTimeout(pollTimer)
	}
	const delay = vlcStatusStore.get() === "connected" ? CONNECTED_POLL_MS : DISCONNECTED_POLL_MS
	pollTimer = setTimeout(() => {
		pollTimer = null
		void runPollTick()
	}, delay)
}

async function runPollTick(): Promise<void> {
	if (!pollingActive || document.visibilityState === "hidden") return
	if (pollInFlight) return

	pollInFlight = true
	try {
		await refreshVlcStatus()
	} finally {
		pollInFlight = false
		scheduleNextPoll()
	}
}

function bindVisibilityListener(): void {
	if (visibilityListenerBound) return
	visibilityListenerBound = true

	document.addEventListener("visibilitychange", () => {
		if (!pollingActive) return
		if (document.visibilityState === "hidden") {
			if (pollTimer !== null) {
				clearTimeout(pollTimer)
				pollTimer = null
			}
		} else {
			void runPollTick()
		}
	})
}

function startStatusPolling(): void {
	bindVisibilityListener()
	if (pollingActive) {
		void runPollTick()
		return
	}
	pollingActive = true
	void runPollTick()
}

async function refreshVlcStatus(): Promise<void> {
	if (vlcStatusStore.get() !== "connected") {
		const isConnected = await checkVlcConnection()
		if (!isConnected) return
	}

	try {
		// Reuse main's cached VLC status instead of forcing a redundant HTTP
		// fetch against VLC's single-threaded Lua server every 2s.
		const status = await window.api.vlc.getStatus(false)

		if (status) {
			vlcStatusStore.set("connected")
			const fileChanged = updateFromVlcStatus(status)
			if (status.active && (fileChanged || needsMediaInfoRefresh())) {
				await refreshMediaInfo()
			}
		} else {
			await checkVlcConnection()
		}
	} catch (error) {
		logger.error(`Error refreshing VLC status: ${error}`)
		await checkVlcConnection()
	}
}

export async function initializeVlcStore(): Promise<void> {
	await loadVlcConfig()
	await checkVlcConnection()
	startStatusPolling()
}
