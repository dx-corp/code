pub(crate) const PRELUDE: &str = r#"
(() => {
  const call = globalThis.__host_call;
  const emit = globalThis.__host_text;
  const catalog = JSON.parse(globalThis.__catalog);
  const hiddenInvocations = JSON.parse(globalThis.__hidden_invocations);
  delete globalThis.__host_call;
  delete globalThis.__host_text;
  delete globalThis.__catalog;
  delete globalThis.__hidden_invocations;
  const search = globalThis.__host_search;
  const describe = globalThis.__host_describe;
  const describeNamespace = globalThis.__host_namespace;
  const schema = globalThis.__host_schema;
  const writeStore = globalThis.__host_store;
  const values = new Map(Object.entries(JSON.parse(globalThis.__store)));
  const emitImage = globalThis.__host_image;
  const modelCall = globalThis.__host_model;
  const metadata = globalThis.__host_metadata;
  const namespacePage = globalThis.__host_namespace_page;
  const modelPage = globalThis.__host_model_page;
  const availableModels = globalThis.__host_models;
  for (const name of ["__host_namespace_page","__host_model_page","__host_search","__host_describe","__host_namespace","__host_schema","__host_store","__store","__host_image","__host_model","__host_metadata","__host_models"]) delete globalThis[name];
  const copied = value => JSON.parse(JSON.stringify(value));
  const pending = new Map();
  const tools = Object.create(null);
  const metadataValues = new WeakMap();
  const metadataGetters = ["description","schema","output_schema","namespace","model_operation","model_binding"].map(field => [field,function() {
    let values = metadataValues.get(this);
    if (!values) { values = Object.create(null); metadataValues.set(this,values); }
    if (!Object.prototype.hasOwnProperty.call(values,field)) values[field] = JSON.parse(metadata(this.name,field));
    return values[field];
  }]);
  const identifierOf = name => {
    let identifier = name.replace(/[^a-zA-Z0-9_$]/gu, "_");
    if (!/^[a-zA-Z_$]/.test(identifier)) identifier = "_" + identifier;
    return identifier;
  };
  // An exact name owns its key. A JS identifier made from a name (dots to
  // underscores) is an alias only when no exact name and no other tool's
  // alias is the same: two admitted tools can share one (google.drive.files.get
  // and google_drive.files.get), and a collision must not stop every script
  // in the conversation, only a script that uses the shared alias.
  const exactNames = new Set();
  const aliasOwners = new Map();
  for (const tool of catalog) {
    if (exactNames.has(tool.name)) throw new Error("duplicate tool name: " + tool.name);
    exactNames.add(tool.name);
  }
  for (const tool of catalog) {
    const identifier = identifierOf(tool.name);
    if (identifier === tool.name || exactNames.has(identifier)) continue;
    aliasOwners.set(identifier, [...(aliasOwners.get(identifier) ?? []), tool.name]);
  }
  for (const [identifier, owners] of aliasOwners) {
    if (owners.length < 2) continue;
    const named = owners.map(name => "tools[" + JSON.stringify(name) + "]").join(" or ");
    Object.defineProperty(tools, identifier, { get() { throw new Error("ambiguous tool identifier: " + identifier + " names more than one tool; call " + named); } });
  }
  for (const tool of catalog) {
    delete tool.namespace_instructions;
    const alias = identifierOf(tool.name);
    const identifier = alias !== tool.name && aliasOwners.get(alias)?.length === 1 ? alias : tool.name;
    const invoke = args => new Promise((resolve, reject) => {
      const index = call(tool.name, JSON.stringify(args));
      pending.set(index, { resolve, reject });
    });
    Object.defineProperty(tools, tool.name, { value: invoke });
    if (identifier !== tool.name) Object.defineProperty(tools, identifier, { value: invoke });
    for (const [field,get] of metadataGetters) Object.defineProperty(tool,field,{enumerable:true,get});
    tool.identifier = identifier;
    Object.freeze(tool);
  }
  for (const name of hiddenInvocations) {
    if (exactNames.has(name)) throw new Error("hidden invocation shadows an admitted tool: " + name);
    const invoke = args => new Promise((resolve, reject) => {
      const index = call(name, JSON.stringify(args));
      pending.set(index, { resolve, reject });
    });
    Object.defineProperty(tools, name, { value: invoke });
    const alias = identifierOf(name);
    if (alias !== name && !Object.prototype.hasOwnProperty.call(tools, alias)) {
      Object.defineProperty(tools, alias, { value: invoke });
    }
  }
  // Models often write a script call as tools.call({name, arguments}), the
  // shape of their own top-level call. Dispatch it to the same admitted
  // function tools.<name> is, so it keeps that tool's policy and receipts.
  // A catalog tool named "call" keeps the name.
  if (!Object.prototype.hasOwnProperty.call(tools, "call")) {
    // A shared alias is a throwing getter, never a function: read only values.
    const own = name => typeof name === "string" ? Object.getOwnPropertyDescriptor(tools, name)?.value : undefined;
    Object.defineProperty(tools, "call", { value: (request, args) => {
      const named = typeof request === "string" ? request : request?.name ?? request?.tool;
      // An explicit null is an argument, as it is for tools.<name>(null);
      // only a missing one defaults to {}.
      const key = typeof request === "object" && request !== null ? ["arguments", "args", "input"].find(field => Object.prototype.hasOwnProperty.call(request, field)) : undefined;
      const input = typeof request === "string" ? args : key === undefined ? undefined : request[key];
      const invoke = own(named) ?? (typeof named === "string" ? own(named.replace(/[^a-zA-Z0-9_$]/gu, "_")) : undefined);
      if (!invoke) return Promise.reject(new TypeError("tools.call: no admitted tool named " + JSON.stringify(named) + "; call tools.<identifier>(args) with an identifier from ALL_TOOLS (searchTools(query) finds one)"));
      return invoke(input === undefined ? {} : input);
    } });
  }
  const text = value => emit(typeof value === "string" ? value : (JSON.stringify(value) ?? String(value)));
  Object.defineProperty(globalThis, "tools", { value: Object.freeze(tools) });
  Object.defineProperty(globalThis, "ALL_TOOLS", { value: Object.freeze(catalog) });
  Object.defineProperty(globalThis, "text", { value: text });
  Object.defineProperty(globalThis, "image", { value: value => emitImage(JSON.stringify(value)) });
  Object.defineProperty(globalThis, "searchTools", { value: (query,options={}) => JSON.parse(search(query,JSON.stringify(options))) });
  Object.defineProperty(globalThis, "describeTool", { value: name => JSON.parse(describe(name)) ?? undefined });
  Object.defineProperty(globalThis, "getToolSchema", { value: (name,options={}) => JSON.parse(schema(name,JSON.stringify(options))) });
  Object.defineProperty(globalThis, "describeNamespacePage", { value: (name,options={}) => JSON.parse(namespacePage(name,JSON.stringify(options))) ?? undefined });
  Object.defineProperty(globalThis, "describeNamespace", { value: name => JSON.parse(describeNamespace(name)) ?? undefined });
  Object.defineProperty(globalThis, "store", { value: (key,value) => {
    if (typeof key !== "string") throw new TypeError("store key must be a string");
    const json = value === undefined ? "null" : JSON.stringify(value);
    if (json === undefined) throw new TypeError("store value must be JSON serializable");
    writeStore(key,json,value === undefined);
    if (value === undefined) values.delete(key); else values.set(key,JSON.parse(json));
  } });
  Object.defineProperty(globalThis, "load", { value: key => {
    if (typeof key !== "string") throw new TypeError("store key must be a string");
    return values.has(key) ? copied(values.get(key)) : undefined;
  } });
  const invokeModel = (operation,selector,args) => {
    const request=JSON.parse(modelCall(operation,JSON.stringify(selector ?? {}),JSON.stringify(args)));
    return tools[request.name](request.args);
  };
  Object.defineProperty(globalThis, "models", { value: Object.freeze({
    list: (options={}) => JSON.parse(modelPage(JSON.stringify(options))),
    getAvailable: () => JSON.parse(availableModels()),
    classify: (selector,args) => invokeModel("classify",selector,args),
    generateImages: (selector,args) => invokeModel("generateImages",selector,args)
  }) });
  Object.defineProperty(globalThis, "console", { value: Object.freeze({
    log: (...values) => values.forEach(text),
    info: (...values) => values.forEach(text),
    warn: (...values) => values.forEach(text),
    error: (...values) => values.forEach(text)
  }) });
  return json => {
    for (const response of JSON.parse(json)) {
      const handlers = pending.get(response.index);
      pending.delete(response.index);
      if (response.error !== undefined) handlers.reject(new Error(response.error));
      else handlers.resolve(response.value);
    }
  };
})()
"#;
