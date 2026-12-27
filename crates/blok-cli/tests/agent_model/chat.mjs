// The person's words are the script: "call:find {..} then call:refund {..} then say:done".
export default function execute(input) {
  const usage = { input: 100, output: 10 };
  const last = input.messages.findLastIndex((m) => m.role === "user");
  const script = input.messages[last].content.split(" then ");
  const turn = input.messages.slice(last).filter((m) => m.role === "assistant").length;
  const part = script[Math.min(turn, script.length - 1)];
  if (part === "see") return { text: JSON.stringify(input.messages.slice(last + 1)), stopReason: "end", usage };
  if (part === "tools") return { text: JSON.stringify(input.tools), stopReason: "end", usage };
  if (part.startsWith("say:")) return { text: part.slice(4), stopReason: "end", usage };
  const toolCalls = part.split(" and ").map((one, i) => {
    const [, name, args] = /^call:(\S+) (.*)$/.exec(one);
    return { id: `c${turn}_${i}`, name, input: JSON.parse(args) };
  });
  return { text: "", toolCalls, stopReason: "tool_use", usage };
}
