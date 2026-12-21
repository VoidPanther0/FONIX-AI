// Automatic-JSX runtime shim. The bundle ships its own (production) React runtime, exported as `j`
// from ./bundle/markdown-*.js. Compiled JSX (`react/jsx-runtime` / `react/jsx-dev-runtime`) is aliased
// here by vite.config.js so the whole app uses exactly ONE copy of React.
import { j } from "./bundle/markdown-BE2dNmuO.js";

export const Fragment = j.Fragment;
export const jsx = j.jsx;
export const jsxs = j.jsxs;
// dev-runtime signature: (type, props, key, isStaticChildren, source, self)
export const jsxDEV = (type, props, key) => j.jsx(type, props, key);
