// Otherwise `next dev` writes agent instructions into the app, which an agent under evaluation would read.
export default { agentRules: false, experimental: { agentUpgrade: false } };
