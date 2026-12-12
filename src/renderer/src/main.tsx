import "@renderer/bridge/tauri-bridge"
import "@renderer/styles/globals.css"

import App from "@renderer/App"
import { logger } from "@renderer/lib/utils"
import React from "react"
import ReactDOM from "react-dom/client"

function formatError(value: unknown): string {
	if (value instanceof Error) {
		return value.stack ?? `${value.name}: ${value.message}`
	}
	return String(value)
}

window.addEventListener("error", (event) => {
	logger.error(`Uncaught error: ${formatError(event.error ?? event.message)}`)
})

window.addEventListener("unhandledrejection", (event) => {
	logger.error(`Unhandled promise rejection: ${formatError(event.reason)}`)
})

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
	<React.StrictMode>
		<App />
	</React.StrictMode>,
)
