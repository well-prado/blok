#!/usr/bin/env python3
"""boto3, the AWS SDK as it comes, against an S3 server (part of scripts/s3-parity.sh)."""
import os
import urllib.request

import boto3
from botocore.config import Config
from botocore.exceptions import ClientError

s3 = boto3.client(
    "s3",
    endpoint_url=os.environ["S3_ENDPOINT"],
    aws_access_key_id=os.environ["S3_ACCESS_KEY"],
    aws_secret_access_key=os.environ["S3_SECRET_KEY"],
    region_name="us-east-1",
    # Presigned URLs are Signature V2 unless asked.
    config=Config(signature_version="s3v4", s3={"addressing_style": "path"}, proxies={}),
)
bucket = "sdk-clients"
s3.create_bucket(Bucket=bucket)

# upload_file cuts it in parts, sent at once, each with a checksum trailer.
big = os.urandom(20 << 20)
with open("/tmp/s3-parity-big", "wb") as f:
    f.write(big)
s3.upload_file("/tmp/s3-parity-big", bucket, "big", ExtraArgs={"Metadata": {"a": "b"}})
os.remove("/tmp/s3-parity-big")
got = s3.get_object(Bucket=bucket, Key="big")
assert got["Body"].read() == big and got["Metadata"] == {"a": "b"}
assert s3.get_object(Bucket=bucket, Key="big", Range="bytes=8388600-8388615")["Body"].read() == big[8388600:8388616]

for algorithm in ("CRC32", "SHA1", "SHA256"):
    s3.put_object(Bucket=bucket, Key=f"sum/{algorithm}", Body=b"x" * 3000, ChecksumAlgorithm=algorithm)
s3.put_object(Bucket=bucket, Key="sum/é +&?.txt", Body=b"")
keys = [o["Key"] for page in s3.get_paginator("list_objects_v2").paginate(Bucket=bucket, Prefix="sum/", PaginationConfig={"PageSize": 2}) for o in page["Contents"]]
assert keys == ["sum/CRC32", "sum/SHA1", "sum/SHA256", "sum/é +&?.txt"], keys

s3.copy_object(Bucket=bucket, Key="copy", CopySource={"Bucket": bucket, "Key": "sum/é +&?.txt"})
url = s3.generate_presigned_url("put_object", Params={"Bucket": bucket, "Key": "signed"}, ExpiresIn=60)
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
assert opener.open(urllib.request.Request(url, data=b"from a browser", method="PUT")).status == 200
assert s3.get_object(Bucket=bucket, Key="signed")["Body"].read() == b"from a browser"

try:
    s3.head_object(Bucket=bucket, Key="nothing")
    raise AssertionError("found nothing")
except ClientError as e:
    assert e.response["ResponseMetadata"]["HTTPStatusCode"] == 404

everything = [{"Key": o["Key"]} for o in s3.list_objects_v2(Bucket=bucket)["Contents"]]
assert not s3.delete_objects(Bucket=bucket, Delete={"Objects": everything}).get("Errors")
s3.delete_bucket(Bucket=bucket)
print("boto3 ok")
