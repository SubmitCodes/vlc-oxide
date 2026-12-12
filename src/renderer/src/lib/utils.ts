import { type ClassValue, clsx } from "clsx"
import { twMerge } from "tailwind-merge"
import { logToBackend } from "../bridge/tauri-bridge"

export function cn(...inputs: ClassValue[]): string {
	return twMerge(clsx(inputs))
}

function formatArgs(message: string, args: unknown[]): string {
	if (args.length === 0) return message
	try {
		return `${message} ${JSON.stringify(args)}`
	} catch {
		return `${message} ${args.map(String).join(" ")}`
	}
}

export const logger = {
	info(message: string, ...args: unknown[]): void {
		logToBackend("info", formatArgs(message, args))
	},
	warn(message: string, ...args: unknown[]): void {
		logToBackend("warn", formatArgs(message, args))
	},
	error(message: string, ...args: unknown[]): void {
		logToBackend("error", formatArgs(message, args))
	},
}
