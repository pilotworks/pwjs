// Functions of the engine that are easier to write in JS, mostly because they wait for
// promises. See `self_hosted.rs`, which also has the helpers that this gets.
//
// Scripts can replace the methods of builtins, so this only uses syntax and the helpers.
(function (helpers) {
  'use strict';
  const {
    accessorFunctions, append, asyncIterator, iterator, call, construct, createDataProperty,
    defineMethod, disposeNext, getMethod, getPrivate, hasPrivate, setPrivate, isCallable, isConstructor, isObject, newArray, setLength, suppress, takeResources,
    privateName, toLength, toObject, typeError,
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

  // Decorators: https://tc39.es/proposal-decorators/
  //
  // `records` has an array for each element of a class, after a list of functions for the class
  // itself. Everything in there is an own element, so changes to `Array.prototype` do not
  // matter. The private names never leave these functions.
  const KIND = 0, IS_STATIC = 1, IS_PRIVATE = 2, KEY = 3, VALUE = 4, DECORATORS = 5, STORAGE = 6,
    INITIALIZERS = 7, EXTRA = 8;
  const KINDS = ['method', 'getter', 'setter', 'field', 'accessor'];
  const GETTER = 1, SETTER = 2, FIELD = 3, ACCESSOR = 4;

  // https://tc39.es/proposal-decorators/#sec-createaddinitializerfunction
  const initializerAdder = (list, state) => function addInitializer(initializer) {
    if (state.isFinished) typeError('it is too late to add an initializer');
    if (!isCallable(initializer)) typeError('an initializer has to be a function');
    append(list, initializer);
  };

  // https://tc39.es/proposal-decorators/#sec-createdecoratoraccessobject
  function createAccess(kind, key, isPrivate) {
    const access = {
      has: isPrivate ? object => hasPrivate(object, key) : object => key in object,
    };
    if (kind !== SETTER) {
      access.get = isPrivate ? object => getPrivate(object, key) : object => object[key];
    }
    if (kind === SETTER || kind === FIELD || kind === ACCESSOR) {
      access.set = isPrivate
        ? (object, value) => setPrivate(object, key, value)
        : (object, value) => { object[key] = value; };
    }
    return access;
  }

  // Calls the decorators of an element, the last one first.
  // https://tc39.es/proposal-decorators/#sec-applydecoratorstoelementdefinition
  function decorate(record) {
    const decorators = record[DECORATORS];
    if (decorators === undefined) return;
    const kind = record[KIND], isPrivate = record[IS_PRIVATE], key = record[KEY];
    const initializers = record[INITIALIZERS] = newArray(0);
    const extra = record[EXTRA] = newArray(0);
    const name = isPrivate ? privateName(key) : typeof key === 'symbol' ? key : '' + key;
    for (let i = decorators.length - 2; i >= 0; i -= 2) {
      const state = { __proto__: null, isFinished: false };
      const context = {
        kind: KINDS[kind],
        access: createAccess(kind, key, isPrivate),
        static: record[IS_STATIC],
        private: isPrivate,
        name,
        addInitializer: initializerAdder(extra, state),
      };
      const old = record[VALUE];
      const value = kind === ACCESSOR ? { get: old[0], set: old[1] } : old;
      const result = call(decorators[i], decorators[i + 1], value, context);
      state.isFinished = true;
      if (result === undefined) continue;
      if (kind === ACCESSOR) {
        if (!isObject(result)) typeError('a decorator of an accessor has to return an object');
        const { get, set, init } = result;
        for (let j = 0; j < 3; j++) {
          const part = j === 0 ? get : j === 1 ? set : init;
          if (part !== undefined && !isCallable(part)) {
            typeError('`get`, `set` and `init` have to be functions');
          }
        }
        const functions = newArray(0);
        append(functions, get === undefined ? old[0] : get);
        append(functions, set === undefined ? old[1] : set);
        record[VALUE] = functions;
        if (init !== undefined) append(initializers, init);
      } else {
        if (!isCallable(result)) typeError('a decorator has to return a function');
        if (kind === FIELD) append(initializers, result);
        else record[VALUE] = result;
      }
    }
  }

  // Returns the class, which its own decorators can replace.
  // https://tc39.es/proposal-decorators/#sec-runtime-semantics-classdefinitionevaluation
  function applyDecorators(records, constructor, prototype, decorators, name) {
    for (let pass = 0; pass < 4; pass++) {
      const areStatic = pass === 0 || pass === 2, areFields = pass > 1;
      for (let i = 1; i < records.length; i++) {
        const record = records[i], kind = record[KIND], key = record[KEY];
        if (record[IS_STATIC] !== areStatic || (kind === FIELD) !== areFields) continue;
        if (kind === ACCESSOR) record[VALUE] = accessorFunctions(key, record[STORAGE]);
        decorate(record);
        if (areFields) continue;
        const isPrivate = record[IS_PRIVATE];
        const target = areStatic || isPrivate ? constructor : prototype;
        const place = !isPrivate ? 0 : areStatic ? 1 : 2;
        if (kind === ACCESSOR) {
          defineMethod(target, key, record[VALUE][0], GETTER, place);
          defineMethod(target, key, record[VALUE][1], SETTER, place);
        } else {
          defineMethod(target, key, record[VALUE], kind, place);
        }
      }
    }
    if (decorators === undefined) return constructor;
    let value = constructor;
    const extra = records[0] = newArray(0);
    for (let i = decorators.length - 2; i >= 0; i -= 2) {
      const state = { __proto__: null, isFinished: false };
      const context = {
        kind: 'class',
        name: name === '' ? undefined : name,
        addInitializer: initializerAdder(extra, state),
      };
      const result = call(decorators[i], decorators[i + 1], value, context);
      state.isFinished = true;
      if (result === undefined) continue;
      if (!isCallable(result)) typeError('a decorator has to return a function');
      value = result;
    }
    return value;
  }

  // Returns the first value of a field or accessor of `this`. The function of the first
  // decorator runs first.
  function initialValue(records, index, value) {
    const initializers = records[index][INITIALIZERS];
    for (let i = initializers.length - 1; i >= 0; i--) value = call(initializers[i], this, value);
    return value;
  }

  // Runs what decorators passed to `addInitializer`.
  function runExtraInitializers(records, index) {
    const extra = index === 0 ? records[0] : records[index][EXTRA];
    for (let i = 0; i < extra.length; i++) call(extra[i], this);
  }

  return {
    __proto__: null, fromAsync, disposeAsync, disposeAsyncIterator, applyDecorators, initialValue,
    runExtraInitializers,
  };
})
