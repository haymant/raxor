An "invalid element" render error with a selector-string prop
(e.g. resizeHandle=".handle") is usually a prop/API mismatch:
the library expects a React element or render function and tries
to clone the string. Remove/replace the prop; CSS selectors
belong on drag-related props. Do not anchor on duplicate-React
or stale-cache theories without browser evidence.
