import { initializeDiscordStore } from "@renderer/features/discord"
import { initializeVlcStore } from "@renderer/features/vlc"
import { logger } from "@renderer/lib/utils"
import { appStatusStore } from "@renderer/stores/app.store"
import { loadConfig } from "@renderer/stores/config.store"
import { useEffect, useState } from "react"

export function useAppInit(): boolean {
	const [loading, setLoading] = useState(true)

	useEffect(() => {
		let cancelled = false

		async function init(): Promise<void> {
			try {
				const config = await loadConfig()
				if (cancelled) return

				// Release first paint as soon as config is loaded so tray restores
				// open immediately instead of blocking on VLC/Discord network probes.
				setLoading(false)

				if (config && config.isFirstRun !== true) {
					await Promise.all([initializeVlcStore(), initializeDiscordStore()])
				}

				if (!cancelled) {
					appStatusStore.set("ready")
					logger.info("UI ready")
				}
			} catch (error) {
				logger.error(`Initialization error: ${error}`)
				if (!cancelled) {
					appStatusStore.set("error")
					setLoading(false)
				}
			}
		}

		void init()

		return () => {
			cancelled = true
		}
	}, [])

	return loading
}
