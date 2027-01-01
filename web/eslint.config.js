import js from "@eslint/js";
import globals from "globals";
import reactHooks from "eslint-plugin-react-hooks";
import reactRefresh from "eslint-plugin-react-refresh";
import tseslint from "typescript-eslint";
export default tseslint.config(
  { ignores: ["dist"] },
  {
    extends: [js.configs.recommended, ...tseslint.configs.recommended],
    files: ["**/*.{ts,tsx}"],
    languageOptions: { ecmaVersion: 2022, globals: globals.browser },
    plugins: { "react-hooks": reactHooks, "react-refresh": reactRefresh },
    rules: { ...reactHooks.configs.recommended.rules, ...reactRefresh.configs.vite.rules },
  },
  {
    files: ["src/**/*.tsx"],
    ignores: ["src/AppSelect.tsx", "**/*.test.tsx"],
    rules: {
      "no-restricted-syntax": ["error", {
        selector: "JSXOpeningElement[name.name='select']:not(:has(JSXAttribute[name.name='multiple']))",
        message: "单选下拉框请使用 AppSelect，以保持 Web 和桌面端样式一致。",
      }],
      "no-restricted-imports": ["error", {
        paths: [{ name: "@chakra-ui/react", importNames: ["NativeSelect"], message: "请使用 AppSelect。" }],
      }],
    },
  },
);
