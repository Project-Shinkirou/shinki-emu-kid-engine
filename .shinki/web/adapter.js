export function open(module, query, host) {
  return module.openThreadedSession(host, module.userFiles)
}
