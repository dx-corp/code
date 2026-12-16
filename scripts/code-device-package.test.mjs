import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

test("native package preserves the provisioned Code helper and replaces obsolete resources", () => {
  const root=mkdtempSync(join(tmpdir(),"code-device-package-"));
  try {
    const input=join(root,"input"); mkdirSync(input);
    writeFileSync(join(input,"maestro-darwin-arm64"),"native fixture");
    const contents=join(input,"deixic-code-device-darwin-arm64.app","Contents");
    mkdirSync(join(contents,"MacOS"),{recursive:true});
    mkdirSync(join(contents,"_CodeSignature"));
    writeFileSync(join(contents,"MacOS","deixic-code-device"),"helper fixture");
    writeFileSync(join(contents,"embedded.provisionprofile"),"profile fixture");
    writeFileSync(join(contents,"_CodeSignature","CodeResources"),"signature fixture");
    const materialize=()=>{
      const result=spawnSync(process.execPath,[new URL("materialize-native-package.mjs",import.meta.url).pathname,"--input-dir",input],{cwd:root,encoding:"utf8"});
      assert.equal(result.status,0,result.stderr);
    };
    materialize();
    const output=join(root,"vendor","maestro","darwin-arm64","DeixicCodeDevice.app","Contents");
    assert.equal(readFileSync(join(output,"embedded.provisionprofile"),"utf8"),"profile fixture");
    assert.equal(readFileSync(join(output,"_CodeSignature","CodeResources"),"utf8"),"signature fixture");
    assert.ok(statSync(join(output,"MacOS","deixic-code-device")).mode & 0o100);
    writeFileSync(join(output,"obsolete"),"old");
    materialize();
    assert.equal(existsSync(join(output,"obsolete")),false);
  } finally {rmSync(root,{recursive:true,force:true});}
});

test("Code helper build rejects missing signing/provisioning before producing a bundle", () => {
  const result=spawnSync(process.execPath,[new URL("build-code-device.mjs",import.meta.url).pathname,"darwin-arm64","unused.app"],{
    env:{...process.env,MAESTRO_RELEASE_DEVELOPER_ID_AUTHORITY:"",MAESTRO_RELEASE_DEVELOPER_ID_TEAM_IDENTIFIER:"",MAESTRO_CODE_DEVICE_PROVISIONING_PROFILE:""},encoding:"utf8",
  });
  assert.notEqual(result.status,0);
  assert.match(result.stderr,/requires Developer ID|Usage on macOS/);
});

test("platform packages carry one binary each and the launcher runs the installed one", () => {
  const root=mkdtempSync(join(tmpdir(),"platform-packages-"));
  try {
    const source=join(root,"source"); const input=join(source,"input"); mkdirSync(input,{recursive:true});
    const host=`${process.platform}-${process.arch}`;
    const platforms=["darwin-arm64","linux-x64"].includes(host)?["darwin-arm64","linux-x64"]:[host,"linux-x64"];
    for (const platform of platforms) writeFileSync(join(input,`maestro-${platform}`),`#!/bin/sh\necho "${platform} $MAESTRO_PACKAGE_ROOT"\n`);
    writeFileSync(join(source,"package.json"),JSON.stringify({name:"@evalops/deixic-code",version:"9.9.9",license:"MIT",bin:{"deixic-code":"bin/deixic-code",maestro:"bin/maestro"},files:["bin","vendor/maestro"]}));
    const result=spawnSync(process.execPath,[new URL("materialize-native-package.mjs",import.meta.url).pathname,"--input-dir",input,"--platform-packages","npm"],{cwd:source,encoding:"utf8"});
    assert.equal(result.status,0,result.stderr);
    assert.equal(existsSync(join(source,"vendor")),false);
    const manifest=JSON.parse(readFileSync(join(source,"package.json"),"utf8"));
    assert.deepEqual(Object.keys(manifest.optionalDependencies).sort(),platforms.map((p)=>`@evalops/deixic-code-${p}`).sort());
    for (const platform of platforms) {
      const platformManifest=JSON.parse(readFileSync(join(source,"npm",platform,"package.json"),"utf8"));
      assert.equal(platformManifest.name,`@evalops/deixic-code-${platform}`);
      assert.equal(platformManifest.version,"9.9.9");
      assert.deepEqual([platformManifest.os,platformManifest.cpu],platform.split("-").map((v)=>[v]));
      assert.ok(statSync(join(source,"npm",platform,"maestro")).mode & 0o100);
    }
    if (process.platform==="win32" || !platforms.includes(host)) return;
    const pack=(cwd)=>JSON.parse(spawnSync("npm",["pack","--json","--pack-destination",root],{cwd,encoding:"utf8"}).stdout)[0].filename;
    const main=pack(source); const own=pack(join(source,"npm",host));
    const project=join(root,"project"); mkdirSync(project);
    writeFileSync(join(project,"package.json"),"{}");
    const install=spawnSync("npm",["install","--no-audit","--no-fund","--offline",join(root,main),join(root,own)],{cwd:project,encoding:"utf8"});
    assert.equal(install.status,0,install.stderr);
    const run=spawnSync(join(project,"node_modules",".bin","deixic-code"),[],{encoding:"utf8"});
    assert.equal(run.status,0,run.stderr);
    assert.match(run.stdout,new RegExp(`^${host} .*node_modules/@evalops/deixic-code\\n$`));
  } finally {rmSync(root,{recursive:true,force:true});}
});
