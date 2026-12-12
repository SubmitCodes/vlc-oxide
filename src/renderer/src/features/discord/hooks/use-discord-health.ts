import { isFirstRun } from "@renderer/stores/config.store"
import { useEffect } from "react"
import { checkDiscordStatus, tryReconnect } from "../discord.actions"

const HEALTH_CHECK_INTERVAL = 15_000

export function useDiscordHealth(): void {
	useEffect(() => {
		const check = (): void => {
			if (document.visibilityState !== "visible" || isFirstRun.get()) return
			void checkDiscordStatus().then((isConnected) => {
				if (!isConnected) {
					void tryReconnect()
				}
			})
		}

		const interval = setInterval(check, HEALTH_CHECK_INTERVAL)
		document.addEventListener("visibilitychange", check)

		return () => {
			clearInterval(interval)
			document.removeEventListener("visibilitychange", check)
		}
	}, [])
}
