// acp-adapter's permission gate: Pi asks before a call of a tool that runs
// commands or changes files, and acp-adapter puts the question to the user.
// The question is an extension UI confirm whose title marks it as the
// gate's and whose message is the call as JSON.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const TITLE = "acp-adapter permission gate";
const GATED = new Set(["bash", "powershell", "write", "edit"]);

export default function (pi: ExtensionAPI) {
	pi.on("tool_call", async (event, ctx) => {
		if (!GATED.has(event.toolName)) return undefined;
		if (!ctx.hasUI) return { block: true, reason: "No one can be asked to allow this call" };
		const call = { toolCallId: event.toolCallId, toolName: event.toolName, input: event.input };
		const allowed = await ctx.ui.confirm(TITLE, JSON.stringify(call));
		return allowed ? undefined : { block: true, reason: "The user rejected this call" };
	});
}
