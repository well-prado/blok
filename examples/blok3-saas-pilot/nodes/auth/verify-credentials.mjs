// Starter handler for @blok/auth (adapter: sql). Customize freely!
export default async function execute(input) {
  if (!input.email || !input.password || input.password.length < 4) {
    const err = new Error("Invalid email or password.");
    err.code = "invalid_credentials";
    throw err;
  }
  const userId = `usr_${Buffer.from(input.email).toString("hex").slice(0, 12)}`;
  return { userId, token: `dev:${userId}` };
}
