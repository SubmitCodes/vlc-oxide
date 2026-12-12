import { logger } from "@renderer/lib/utils"
import { discordStatusStore, lastReconnectAttemptStore } from "./discord.store"

const RECONNECT_COOLDOWN = 30000

export async function checkDiscordStatus(): Promise<boolean> {
	try {
		const isConnected = await window.api.discord.getStatus()
		const wasConnected = discordStatusStore.get() === "connected"
		const nextStatus = isConnected ? "connected" : "disconnected"

		if (discordStatusStore.get() !== nextStatus) {
			discordStatusStore.set(nextStatus)
		}

		if (!isConnected && wasConnected) {
			logger.info("Discord disconnected - will try to reconnect")
			void tryReconnect()
		}

		return isConnected
	} catch (error) {
		discordStatusStore.set("error")
		logger.error(`Error checking Discord status: ${error}`)
		return false
	}
}

export async function tryReconnect(): Promise<void> {
	const now = Date.now()
	const lastAttempt = lastReconnectAttemptStore.get()

	if (now - lastAttempt < RECONNECT_COOLDOWN) {
		return
	}

	lastReconnectAttemptStore.set(now)
	logger.info("Attempting to reconnect to Discord")

	try {
		const reconnected = await window.api.discord.reconnect()
		if (reconnected) {
			discordStatusStore.set("connected")
			logger.info("Successfully reconnected to Discord")
		} else {
			discordStatusStore.set("disconnected")
			logger.warn("Failed to reconnect to Discord")
		}
	} catch (error) {
		logger.error(`Error during Discord reconnection: ${error}`)
	}
}

export async function initializeDiscordStore(): Promise<void> {
	// Main already owns the Discord RPC connection and presence loop; just read
	// current status so opening the window from tray never blocks on IPC login.
	await checkDiscordStatus()
}
