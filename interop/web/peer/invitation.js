// Run before the page loads (§10.1). Only the current invitation lives in memory.
const takeInvitation = (() => {
  let pending;
  function takeHash() {
    const url = new URL(location.href);
    pending = url.hash.slice(1);
    url.hash = "";
    history.replaceState(null, "", url);
    dispatchEvent(new Event("invitation"));
  }
  if (location.hash) takeHash();
  addEventListener("hashchange", takeHash);
  return () => {
    const fragment = pending;
    pending = undefined;
    return fragment;
  };
})();
