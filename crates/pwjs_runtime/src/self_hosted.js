// Functions of the engine that are easier to write in JS, mostly because they wait for
// promises. See `self_hosted.rs`, which also has the helpers that this gets.
//
// Scripts can replace the methods of builtins, so this only uses syntax and the helpers.
(function (helpers) {
  'use strict';
  const {
    asyncIterator, iterator, call, construct, createDataProperty, disposeNext,
    getMethod, isCallable, isConstructor, isObject, newArray, setLength, suppress, takeResources,
    toLength, toObject, typeError,
  } = helpers;

  // An object that `for await` gets exactly this iterator from.
  const iterableOf = (value, key) => ({ __proto__: null, [key]: () => value });

  // https://tc39.es/ecma262/#sec-array.fromasync
  async function fromAsync(items, mapper = undefined, thisArg = undefined) {
    const isMapping = mapper !== undefined;
    if (isMapping && !isCallable(mapper)) typeError('the mapping function is not callable');
    let method = getMethod(items, asyncIterator);
    let key = asyncIterator;
    if (method === undefined) {
      method = getMethod(items, iterator);
      key = iterator;
    }
    let k = 0;
    if (method !== undefined) {
      const result = isConstructor(this) ? construct(this) : newArray(0);
      const source = call(method, items);
      if (!isObject(source)) typeError('the iterator is not an object');
      for await (const value of iterableOf(source, key)) {
        createDataProperty(result, k, isMapping ? await call(mapper, thisArg, value, k) : value);
        k++;
      }
      setLength(result, k);
      return result;
    }
    const source = toObject(items);
    const length = toLength(source.length);
    const result = isConstructor(this) ? construct(this, length) : newArray(length);
    for (; k < length; k++) {
      let value = await source[k];
      if (isMapping) value = await call(mapper, thisArg, value, k);
      createDataProperty(result, k, value);
    }
    setLength(result, length);
    return result;
  }

  // https://tc39.es/proposal-explicit-resource-management/#sec-asyncdisposablestack.prototype.disposeAsync
  async function disposeAsync() {
    const resources = takeResources(this);
    if (resources === undefined) return;
    let hasFailed = false, error;
    while (true) {
      try {
        // Scripts never see the second argument, which stands for the end.
        const value = disposeNext(resources, helpers);
        if (value === helpers) break;
        await value;
      } catch (newError) {
        error = hasFailed ? suppress(newError, error) : newError;
        hasFailed = true;
      }
    }
    if (hasFailed) throw error;
  }

  // https://tc39.es/proposal-explicit-resource-management/#sec-%asynciteratorprototype%-%symbol.asyncdispose%
  async function disposeAsyncIterator() {
    const method = getMethod(this, 'return');
    if (method !== undefined) await call(method, this);
  }

  return { __proto__: null, fromAsync, disposeAsync, disposeAsyncIterator };
})
