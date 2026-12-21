// The props are what workflows/v1/home/home.json returns (`BlokPages["Home"]`, .blok/pages.d.ts).
export default function Home({ greeting }: BlokPages["Home"]) {
  return (
    <main>
      <h1>{greeting}</h1>
    </main>
  );
}
