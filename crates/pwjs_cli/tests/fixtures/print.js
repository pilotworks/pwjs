function counter() {
  let n = 0;
  return () => ++n;
}
let next = counter();
print(next(), next(), next());
print(undefined, null, 0.5, "xin chào");
print();
