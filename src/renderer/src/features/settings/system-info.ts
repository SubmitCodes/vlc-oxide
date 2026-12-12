import { logger } from "@renderer/lib/utils"

export type SystemInfo =
	| { kind: "loading" }
	| { kind: "ready"; version: string; installedAs: "portable" | "setup"; isPortable: boolean }
	| { kind: "failed" }

let cachedSystemInfo: Extract<SystemInfo, { kind: "ready" }> | null = null

/** Never rejects: a settings screen that cannot read its own version still renders. */
export async function readSystemInfo(): Promise<SystemInfo> {
	if (cachedSystemInfo) {
		return cachedSystemInfo
	}

	try {
		// update:status already reports both currentVersion and isPortable in one
		// IPC round trip; version and install kind are process-immutable constants.
		const status = await window.api.update.getStatus()
		const ready: Extract<SystemInfo, { kind: "ready" }> = {
			kind: "ready",
			version: status.currentVersion,
			installedAs: status.isPortable ? "portable" : "setup",
			isPortable: status.isPortable,
		}
		cachedSystemInfo = ready
		return ready
	} catch (error) {
		logger.error(`Failed to read the app version and install type: ${error}`)
		return { kind: "failed" }
	}
}
