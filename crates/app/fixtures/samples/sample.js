// Plain JavaScript sample
const greet = (name = "world") => `Hello, ${name}!`;

class Counter {
  #count = 0;
  increment() {
    return ++this.#count;
  }
}

console.log(greet(), new Counter().increment());
