FROM node:24-bookworm-slim
WORKDIR /src/web
COPY package.json yarn.lock ./
RUN yarn install --frozen-lockfile --ignore-scripts --non-interactive && yarn cache clean
ENV HOME=/tmp CI=true NO_COLOR=1
RUN mkdir -p node_modules/.vite node_modules/.vite-temp && chown -R 65532:65532 node_modules/.vite node_modules/.vite-temp
USER 65532:65532
ENTRYPOINT ["node", "node_modules/vitest/vitest.mjs", "run", "--maxWorkers=2"]
