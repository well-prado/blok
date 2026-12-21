export default async function execute(input) {
  const text = input.text ?? "x".repeat((input.kb ?? 1) * 1024);
  return { text, bytes: text.length };
}
