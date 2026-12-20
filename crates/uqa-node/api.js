//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

"use strict";

const { HttpEngine, HttpEngineError, HttpSQLStream, HttpNotificationSubscription, NotificationError } = require("./http.js");
const { SQLParam, nativeParameter, registerExtensionValue } = require("./sql-param.js");
const extensions = require("./extensions.js");
const { installNotifications, NotificationSubscription } = require("./notification-native.js");

let binding;

function loadNativeBinding() {
  if (binding === undefined) {
    const candidate = require("./index.js");
    registerExtensionValue(candidate.ExtensionValue);
    installNotifications(candidate.Engine);
    guardEngineMethods(candidate.Engine, candidate);
    installRegistrationWrappers(candidate.Engine);
    binding = candidate;
  }
  return binding;
}

// The exported constructor is inert until embedded functionality is used.
// CommonJS-to-ESM namespace creation can inspect every export without loading an addon.
const Engine = new Proxy(function Engine() {
  throw new TypeError("Engine requires new");
}, {
  construct(_target, args, newTarget) {
    assertEngineCallAllowed();
    if (args.length > 1 || (args[0] != null && !(args[0] instanceof ExtensionRegistry))) {
      throw new TypeError(
        "new Engine() accepts only an optional ExtensionRegistry for an in-memory database. " +
        "For a file, use Engine.open(path), Engine.openAuto(path, key), or Engine.openEncrypted(path, key)."
      );
    }
    const native = loadNativeBinding().Engine;
    return Reflect.construct(native, args, newTarget === Engine ? native : newTarget);
  },
  get(target, key, receiver) {
    if (key === Symbol.hasInstance) {
      return (value) => binding !== undefined && value instanceof binding.Engine;
    }
    if (key === "prototype") return loadNativeBinding().Engine.prototype;
    if (["open", "openAuto", "openEncrypted", "openCompressed",
      "openCompressedEncrypted", "detectDatabaseFile"].includes(key)) {
      return (...args) => engineFunction(loadNativeBinding().Engine, key, args);
    }
    return Reflect.get(target, key, receiver);
  },
});

function engineFunction(receiver, key, args) {
  assertEngineCallAllowed();
  return Reflect.apply(receiver[key], receiver, args);
}

function nativeHandle(name, source = "its backup or restore operation") {
  return new Proxy(function () {
    throw new TypeError(`${name} is created by ${source}`);
  }, {
    get(target, key, receiver) {
      if (key === Symbol.hasInstance) {
        return (value) => binding !== undefined && value instanceof binding[name];
      }
      if (key === "prototype") return loadNativeBinding()[name].prototype;
      if (key === "name") return name;
      return Reflect.get(target, key, receiver);
    },
  });
}

let sqlCallbackDepth = 0;

function runSQLCallback(callback, receiver, args) {
  sqlCallbackDepth += 1;
  try {
    return Reflect.apply(callback, receiver, args);
  } finally {
    sqlCallbackDepth -= 1;
  }
}

function assertEngineCallAllowed() {
  if (sqlCallbackDepth !== 0) {
    throw new Error("Engine methods cannot be called from a JavaScript SQL callback");
  }
}

function guardEngineMethods(engineClass, native) {
  const prototype = engineClass.prototype;
  for (const name of Object.getOwnPropertyNames(prototype)) {
    if (name === "constructor") {
      continue;
    }
    const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
    if (descriptor === undefined || typeof descriptor.value !== "function") {
      continue;
    }
    const method = descriptor.value;
    Object.defineProperty(prototype, name, {
      ...descriptor,
      value(...args) {
        assertEngineCallAllowed();
        if (native !== undefined && (name === "sql" || name === "sqlSync") && args[1] != null) {
          args[1] = args[1].map((value) => nativeParameter(value, native));
        } else if (native !== undefined && (name === "sqlBatch" || name === "sqlBatchSync") && Array.isArray(args[0])) {
          args[0] = args[0].map(([query, params]) => [query, params.map((value) => nativeParameter(value, native))]);
        }
        return Reflect.apply(method, this, args);
      },
    });
  }
}

function wrapAggregateFactory(factory) {
  return function wrappedAggregateFactory() {
    return runSQLCallback(
      () => {
        const state = Reflect.apply(factory, undefined, []);
        if (state === null || typeof state !== "object") {
          return state;
        }
        if (typeof state.then === "function") {
          return state;
        }
        const observe = state.observe ?? state.step;
        const finish = state.finish ?? state.finalize;
        if (typeof observe !== "function" || typeof finish !== "function") {
          return state;
        }
        return {
          observe(...args) {
            return runSQLCallback(observe, state, args);
          },
          finish() {
            return runSQLCallback(finish, state, []);
          },
        };
      },
      undefined,
      [],
    );
  };
}

function installRegistrationWrappers(engineClass) {
  const prototype = engineClass.prototype;
  const registerScalarFunction = prototype.registerScalarFunction;
  const registerTableFunction = prototype.registerTableFunction;
  const registerAggregateFunction = prototype.registerAggregateFunction;

  prototype.registerScalarFunction = function registerScalarFunctionWithBoundary(
    name,
    callback,
    options,
  ) {
    assertEngineCallAllowed();
    if (typeof callback !== "function") {
      throw new TypeError("scalar SQL callback must be a function");
    }
    const wrapped = (...args) => runSQLCallback(callback, undefined, args);
    return Reflect.apply(registerScalarFunction, this, [name, wrapped, options]);
  };

  prototype.registerTableFunction = function registerTableFunctionWithBoundary(
    name,
    callback,
    options,
  ) {
    assertEngineCallAllowed();
    if (typeof callback !== "function") {
      throw new TypeError("table SQL callback must be a function");
    }
    const wrapped = (...args) => runSQLCallback(callback, undefined, args);
    return Reflect.apply(registerTableFunction, this, [name, wrapped, options]);
  };

  prototype.registerAggregateFunction = function registerAggregateFunctionWithBoundary(
    name,
    factory,
    options,
  ) {
    assertEngineCallAllowed();
    if (typeof factory !== "function") {
      throw new TypeError("aggregate SQL callback factory must be a function");
    }
    return Reflect.apply(registerAggregateFunction, this, [
      name,
      wrapAggregateFactory(factory),
      options,
    ]);
  };
}

guardEngineMethods(HttpEngine);

class ExtensionRegistry {
  constructor(packages) {
    assertEngineCallAllowed();
    const native = loadNativeBinding();
    return new native.ExtensionRegistry(packages.map(pkg => {
      const {registration, artifact, dispatch} = pkg.deployment(native.PACKAGE_PROTOCOL);
      return {registration, artifact, dispatch: (...args) => runSQLCallback(dispatch, undefined, args)};
    }));
  }

  static [Symbol.hasInstance](value) {
    return binding !== undefined && value instanceof binding.ExtensionRegistry;
  }
}

module.exports.ExtensionValue = nativeHandle("ExtensionValue", "the engine");
module.exports.ExtensionRegistry = ExtensionRegistry;
Object.defineProperty(module.exports, "PACKAGE_PROTOCOL", { get: () => loadNativeBinding().PACKAGE_PROTOCOL });
module.exports.Access = extensions.Access;
module.exports.Counter = extensions.Counter;
module.exports.Documents = extensions.Documents;
module.exports.ExtensionPackage = extensions.ExtensionPackage;
module.exports.InvalidInput = extensions.InvalidInput;
module.exports.Payload = extensions.Payload;
module.exports.Read = extensions.Read;
module.exports.Replace = extensions.Replace;
module.exports.Rows = extensions.Rows;
module.exports.Stage = extensions.Stage;
module.exports.Unknown = extensions.Unknown;
module.exports.BackupJob = nativeHandle("BackupJob");
module.exports.BackupListing = nativeHandle("BackupListing");
module.exports.BackupRepository = nativeHandle("BackupRepository");
module.exports.RestoreJob = nativeHandle("RestoreJob");
module.exports.createBackupRepository = (...args) => engineFunction(loadNativeBinding(), "createBackupRepository", args);
module.exports.openBackupRepository = (...args) => engineFunction(loadNativeBinding(), "openBackupRepository", args);
module.exports.Engine = Engine;
module.exports.HttpEngine = HttpEngine;
module.exports.HttpEngineError = HttpEngineError;
module.exports.HttpSQLStream = HttpSQLStream;
module.exports.HttpNotificationSubscription = HttpNotificationSubscription;
module.exports.NotificationError = NotificationError;
module.exports.NotificationSubscription = NotificationSubscription;
module.exports.SQLParam = SQLParam;
module.exports.detectDatabaseFile = (...args) => engineFunction(loadNativeBinding(), "detectDatabaseFile", args);
module.exports.JSFunctionVolatility = Object.freeze({ Volatile: "volatile", Stable: "stable", Immutable: "immutable" });
module.exports.migratePythonDB = (...args) => engineFunction(loadNativeBinding(), "migratePythonDB", args);
module.exports.open = (...args) => engineFunction(loadNativeBinding(), "open", args);
module.exports.openAuto = (...args) => engineFunction(loadNativeBinding(), "openAuto", args);
module.exports.openCompressed = (...args) => engineFunction(loadNativeBinding(), "openCompressed", args);
module.exports.openCompressedEncrypted = (...args) => engineFunction(loadNativeBinding(), "openCompressedEncrypted", args);
module.exports.openEncrypted = (...args) => engineFunction(loadNativeBinding(), "openEncrypted", args);
module.exports.tensor = SQLParam.tensor;
module.exports.vector = SQLParam.vector;
