// Starter Bun TypeScript handler for demo/greet@1. Edit freely!
export default async function execute(input: { name: string }): Promise<{ greeting: string }> {
  return { greeting: `Hello, ${input.name}!` };
}
